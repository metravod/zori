//! HTTP handlers for Zori Crew (§4.2).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path as AxPath, Query, State};
use axum::http::{header, Extensions, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncReadExt;

use super::*;
use crate::config::{
    CrewConfig, CrewLandMode, CrewWorkspaceMode, Flow, FlowMode, ResolvedCrewConfig,
};
use crate::crew::context::{is_connector_resumable, is_member_read_only};
use crate::crew::model::{CrewArtifact, CrewMessageKind, CrewState};
use crate::crew::{CrewCoordinator, CrewError};
use crate::state::{RunKind, RunState};

pub(super) struct CrewApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl From<CrewError> for CrewApiError {
    fn from(err: CrewError) -> Self {
        let code = err.code();
        let message = err.message().to_string();
        let status = match err {
            CrewError::BadRequest { .. } => StatusCode::BAD_REQUEST,
            CrewError::Forbidden { .. } => StatusCode::FORBIDDEN,
            CrewError::NotFound { .. } => StatusCode::NOT_FOUND,
            CrewError::Conflict { .. } => StatusCode::CONFLICT,
            CrewError::PayloadTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            CrewError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self {
            status,
            code,
            message,
        }
    }
}

impl From<ApiError> for CrewApiError {
    fn from(ApiError(status, message): ApiError) -> Self {
        Self {
            status,
            code: "error",
            message,
        }
    }
}

impl IntoResponse for CrewApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({
                "error": self.message,
                "code": self.code,
            })),
        )
            .into_response()
    }
}

fn require_operator(extensions: &Extensions) -> Result<(), CrewApiError> {
    match extensions.get::<super::auth::CallerIdentity>() {
        Some(super::auth::CallerIdentity::Agent(_)) => Err(CrewApiError {
            status: StatusCode::FORBIDDEN,
            code: "operator_only",
            message: "this endpoint is restricted to the operator".to_string(),
        }),
        _ => Ok(()),
    }
}

fn require_crew_agent(
    extensions: &Extensions,
) -> Result<crate::control::AgentClaims, CrewApiError> {
    match extensions.get::<super::auth::CallerIdentity>() {
        Some(super::auth::CallerIdentity::Agent(claims))
            if claims.has_scope(crate::control::AgentScope::Crew) =>
        {
            Ok(claims.clone())
        }
        _ => Err(CrewApiError {
            status: StatusCode::FORBIDDEN,
            code: "crew_agent_required",
            message: "this endpoint requires a scoped Crew agent token".to_string(),
        }),
    }
}

fn require_crew_coordinator(
    state: &AppState,
    id: &str,
) -> Result<(RunHandle, Arc<CrewCoordinator>), CrewApiError> {
    let m = lookup(state, id)?;
    let Some(coord) = m.crew.clone() else {
        return Err(CrewApiError {
            status: StatusCode::BAD_REQUEST,
            code: "not_crew",
            message: format!("run '{id}' is not a Crew run"),
        });
    };
    Ok((m, coord))
}

/// Boot a validated Crew-mode [`Flow`], registering its [`CrewCoordinator`]
/// without auto-launching any member tasks. `template_path` is the saved
/// flow file this crew was booted from (`None` for canvas-created crews) —
/// recorded as `RunOrigin::Template` provenance.
pub(super) async fn boot_crew_flow(
    state: Arc<AppState>,
    mut flow: Flow,
    extra_inputs: Vec<(String, String)>,
    template_path: Option<PathBuf>,
) -> anyhow::Result<String> {
    use anyhow::Context;
    anyhow::ensure!(
        !state.shutdown.is_fired(),
        "console is shutting down; not creating a new crew"
    );
    flow.mode = FlowMode::Crew;
    crate::husky::expand(&mut flow).map_err(|errors| anyhow::anyhow!(errors.join("; ")))?;
    if let Some(cwd) = &flow.cwd {
        let abs = crate::artifacts::absolute(cwd);
        anyhow::ensure!(
            abs.is_dir(),
            "crew cwd does not exist or is not a directory: {}",
            abs.display()
        );
    }
    validate_flow_spec(&flow).map_err(|errs| anyhow::anyhow!(errs.join("; ")))?;
    let crew_plan = plan(&flow)?;

    let wanted = crate::artifacts::new_run_id(&flow.name);
    let (run_dir, run_id) = crate::artifacts::reserve_run_dir(&state.runs_root, &wanted)
        .with_context(|| format!("reserving run dir for '{wanted}'"))?;
    let ownership = super::runs::lock_run_directory(&run_dir)?;
    let sessions_dir = run_dir.join("sessions");

    let flow_path = run_dir.join("flow.yml");
    let yaml = crate::husky::snapshot_yaml(&flow)?;
    tokio::fs::write(&flow_path, yaml)
        .await
        .context("saving crew flow.yml")?;

    let tracked = TrackedRun::new(
        flow.clone(),
        crew_plan.clone(),
        &extra_inputs,
        run_dir.clone(),
        sessions_dir,
    )
    .with_context(|| format!("initialising crew '{run_id}'"))?
    .with_external_shutdown()
    .with_control(state.run_control());

    let tasks_meta: Vec<crate::state::TaskMeta> = flow
        .tasks
        .iter()
        .map(|t| {
            (
                t.id.clone(),
                t.harness.clone(),
                t.model.clone(),
                t.optional,
                Vec::new(),
            )
        })
        .collect();

    let resolved_cfg = ResolvedCrewConfig::from_flow(&flow);
    if resolved_cfg.workspace == CrewWorkspaceMode::Worktree {
        let project_cwd = flow
            .cwd
            .as_deref()
            .map(crate::artifacts::absolute)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let trunk_run_dir = run_dir.clone();
        let trunk_run_id = run_id.clone();
        let land_target = resolved_cfg.land_target.clone();
        tokio::task::spawn_blocking(move || {
            crate::crew::workspace::CrewTrunk::ensure(
                &trunk_run_dir,
                &project_cwd,
                &trunk_run_id,
                land_target.as_deref(),
            )
        })
        .await
        .map_err(|e| anyhow::anyhow!("joining crew trunk initialisation: {e}"))?
        .map_err(|e| anyhow::anyhow!("initialising crew trunk: {e:#}"))?;
    }

    let mut run_state = RunState::new(
        run_id.clone(),
        flow.name.clone(),
        flow_path,
        Some(run_dir.clone()),
        crew_plan.levels.clone(),
        &tasks_meta,
    );
    run_state.kind = RunKind::Crew;
    run_state.is_chat = false;
    run_state.origin = template_path
        .as_deref()
        .map(|p| crate::state::RunOrigin::template(&state.flows_root, p));
    let initial_paused = flow.crew.as_ref().is_some_and(|c| c.auto_paused);
    run_state.crew = Some(CrewState::from_config(resolved_cfg, initial_paused));

    for t in &flow.tasks {
        if let Some(n) = run_state.nodes.get_mut(&t.id) {
            n.permission_mode = t.permission_mode.or(flow.permission_mode);
            n.role = t.role.clone();
            n.resumable = Some(
                crate::runner::connector_for(&flow, t)
                    .map(|c| is_connector_resumable(&c))
                    .unwrap_or(true),
            );
        }
    }

    let emitter = Emitter::new(run_state);
    super::runs::write_state_snapshot(&run_dir.join("state.json"), &emitter.persistence_snapshot())
        .await
        .context("persisting initial crew state")?;

    let persister = spawn_persister(emitter.clone(), run_dir, ownership);
    let coordinator = CrewCoordinator::new(emitter.clone(), tracked.clone());

    runs_guard(&state.runs).insert(
        run_id.clone(),
        ManagedRun {
            emitter,
            tracked: tracked.clone(),
            persister,
            crew: Some(coordinator.clone()),
        },
    );

    if state.shutdown.is_fired() {
        tracked.shutdown();
    } else {
        let coord_bg = coordinator.clone();
        state.spawn_driver(async move {
            coord_bg.run_loop().await;
        });
    }

    Ok(run_id)
}

/// Apply the product default for a newly created Crew: isolated worktrees in a
/// git checkout unless the caller explicitly chose shared/worktree. Existing
/// Crews never pass through here, so their mode remains unchanged.
pub(crate) fn apply_crew_workspace_default(flow: &mut Flow) {
    if flow.crew.as_ref().and_then(|crew| crew.workspace).is_some() {
        return;
    }
    let cwd = flow
        .cwd
        .as_deref()
        .map(crate::artifacts::absolute)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    if matches!(crate::crew::diff::find_git_root(&cwd), Ok(Some(_))) {
        flow.crew.get_or_insert_with(CrewConfig::default).workspace =
            Some(CrewWorkspaceMode::Worktree);
    }
}

/// `POST /api/crews` — create and register a persistent Crew (§4.2.1).
pub(super) async fn create_crew(
    State(state): State<Arc<AppState>>,
    extensions: Extensions,
    Json(raw): Json<serde_json::Value>,
) -> Result<(StatusCode, Json<serde_json::Value>), CrewApiError> {
    require_operator(&extensions)?;
    if state.shutdown.is_fired() {
        return Err(CrewApiError {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "shutting_down",
            message: "console is shutting down".to_string(),
        });
    }
    let mut flow: Flow = serde_json::from_value(raw).map_err(|e| CrewApiError {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_crew_spec",
        message: format!("invalid crew spec: {e}"),
    })?;
    flow.mode = FlowMode::Crew;
    apply_crew_workspace_default(&mut flow);
    let run_id = boot_crew_flow(state, flow, Vec::new(), None)
        .await
        .map_err(|e| CrewApiError {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_crew_spec",
            message: format!("{e:#}"),
        })?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "run_id": run_id,
            "kind": "crew",
        })),
    ))
}

#[derive(Debug, Deserialize)]
pub(super) struct SaveTeamReq {
    /// Template file name (slugified like `save_flow`; defaults to the
    /// crew's flow name).
    #[serde(default)]
    name: Option<String>,
    /// Replace an existing template file of the same name.
    #[serde(default)]
    overwrite: bool,
}

/// `POST /api/runs/:id/crew/save` — persist a live Crew as a reusable team
/// template in the flows library (Teams / Pipelines / Research P0, ADR
/// teams-pipelines-research §1.2). The run's `flow.yml` snapshot is parsed
/// back into a [`Flow`] — which drops any runtime keys the snapshot may
/// carry — forced to `mode: crew`, validated and written under `flows_root`.
pub(super) async fn crew_save_team(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
    Json(req): Json<SaveTeamReq>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let m = lookup(&state, &id)?;
    let snap = m.emitter.persistence_snapshot();
    if !snap.kind.is_crew() {
        return Err(CrewApiError {
            status: StatusCode::BAD_REQUEST,
            code: "not_crew",
            message: format!("run '{id}' is not a Crew run"),
        });
    }
    let Some(run_dir) = snap.out_dir.clone() else {
        return Err(CrewApiError {
            status: StatusCode::BAD_REQUEST,
            code: "no_flow_snapshot",
            message: format!("run '{id}' has no run directory"),
        });
    };
    let snapshot_path = run_dir.join("flow.yml");
    let text = tokio::fs::read_to_string(&snapshot_path)
        .await
        .map_err(|e| CrewApiError {
            status: StatusCode::BAD_REQUEST,
            code: "no_flow_snapshot",
            message: format!("reading {}: {e}", snapshot_path.display()),
        })?;
    let mut flow: Flow = serde_yaml::from_str(&text).map_err(|e| CrewApiError {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_flow_snapshot",
        message: format!("parsing {}: {e}", snapshot_path.display()),
    })?;
    flow.mode = FlowMode::Crew;
    validate_flow_spec(&flow).map_err(|errs| CrewApiError {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_crew_spec",
        message: errs.join("; "),
    })?;
    let base = slug(req.name.as_deref().unwrap_or(&flow.name));
    let path = state.flows_root.join(format!("{base}.yml"));
    if path.exists() && !req.overwrite {
        return Err(CrewApiError {
            status: StatusCode::CONFLICT,
            code: "flow_exists",
            message: format!("{} already exists", path.display()),
        });
    }
    tokio::fs::create_dir_all(&state.flows_root)
        .await
        .map_err(|e| CrewApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "write_failed",
            message: format!("creating {}: {e}", state.flows_root.display()),
        })?;
    // Re-serialise rather than copying the snapshot verbatim: the parse
    // above already dropped runtime keys, and the output is a clean template
    // (the "# zori run: expanded task presets" snapshot header goes with it).
    let yaml = serde_yaml::to_string(&flow).map_err(|e| CrewApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "write_failed",
        message: format!("serialising team template: {e}"),
    })?;
    let yaml = format!("# zori team — saved from crew run {id}\n{yaml}");
    tokio::fs::write(&path, yaml)
        .await
        .map_err(|e| CrewApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "write_failed",
            message: format!("writing {}: {e}", path.display()),
        })?;
    Ok(Json(json!({ "path": path.to_string_lossy() })))
}

/// `GET /api/runs/:id/crew/state` (§4.2.4).
pub(super) async fn crew_state(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    let (m, _) = require_crew_coordinator(&state, &id)?;
    let flow = m.tracked.effective_flow();
    let tasks_by_id: BTreeMap<String, Task> = flow
        .tasks
        .iter()
        .map(|t| (t.id.clone(), t.clone()))
        .collect();
    let payload = m.emitter.read(|st| {
        let crew = st.crew.as_ref().expect("crew state");
        let members: Vec<serde_json::Value> = st
            .nodes
            .values()
            .map(|n| {
                let task = tasks_by_id.get(&n.id);
                let conn = task.and_then(|t| crate::runner::connector_for(&flow, t).ok());
                let read_only = match (task, conn.as_ref()) {
                    (Some(t), Some(c)) => is_member_read_only(&flow, t, c),
                    (Some(t), None) => t.read_only,
                    _ => false,
                };
                let resumable = n
                    .resumable
                    .or_else(|| conn.as_ref().map(is_connector_resumable))
                    .unwrap_or(true);
                let active_inv = crew.active_invocation_for(&n.id).map(|i| i.id.clone());
                let queue_len = crew.queues.get(&n.id).map_or(0, Vec::len);
                let waiting_replies = crew.waiting_replies_for(&n.id);
                json!({
                    "id": n.id,
                    "role": n.role.clone().or_else(|| task.and_then(|t| t.role.clone())),
                    "harness": n.harness,
                    "model": n.model,
                    "permission_mode": n.permission_mode,
                    "read_only": read_only,
                    "status": n.status,
                    "resumable": resumable,
                    "has_session": n.session.is_some(),
                    "active_invocation": active_inv,
                    "queue_len": queue_len,
                    "waiting_replies": waiting_replies,
                })
            })
            .collect();
        let ask_waits: Vec<_> = crew.ask_waits.values().cloned().collect();
        json!({
            "run_id": st.run_id,
            "version": crew.version,
            "auto_paused": crew.auto_paused,
            "config": crew.config,
            "members": members,
            "chains": crew.chains,
            "queues": crew.queues,
            "ask_waits": ask_waits,
            "integration_blockers": crew.integration_blockers.clone(),
            "messages_count": crew.messages.len(),
            "invocations_count": crew.invocations.len(),
            "artifacts_count": crew.artifacts.len(),
        })
    });
    Ok(Json(payload))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CrewMessagesQuery {
    #[serde(default)]
    after_seq: u64,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    chain_id: Option<String>,
    #[serde(default)]
    member: Option<String>,
}

/// `GET /api/runs/:id/crew/messages` (§4.2.4).
pub(super) async fn crew_messages(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Query(q): Query<CrewMessagesQuery>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    let (m, _) = require_crew_coordinator(&state, &id)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let payload = m.emitter.read(|st| {
        let crew = st.crew.as_ref().expect("crew state");
        let filtered: Vec<_> = crew
            .messages
            .iter()
            .filter(|msg| msg.seq > q.after_seq)
            .filter(|msg| q.chain_id.as_deref().is_none_or(|cid| msg.chain_id == cid))
            .filter(|msg| {
                q.member
                    .as_deref()
                    .is_none_or(|mem| msg.author == mem || msg.to.iter().any(|t| t == mem))
            })
            .collect();
        let has_more = filtered.len() > limit;
        let page: Vec<_> = filtered.into_iter().take(limit).cloned().collect();
        let next_after_seq = page.last().map_or(q.after_seq, |m| m.seq);
        let mut artifacts: BTreeMap<String, CrewArtifact> = BTreeMap::new();
        for msg in &page {
            for aid in &msg.artifacts {
                if let Some(art) = crew.artifacts.get(aid) {
                    artifacts.insert(aid.clone(), art.clone());
                }
            }
        }
        json!({
            "version": crew.version,
            "messages": page,
            "artifacts": artifacts,
            "has_more": has_more,
            "next_after_seq": next_after_seq,
        })
    });
    Ok(Json(payload))
}

#[derive(Debug, Deserialize)]
pub(super) struct SendUserMessageReq {
    to: Vec<String>,
    body: String,
    #[serde(default)]
    reply_to: Option<String>,
    #[serde(default)]
    new_session: bool,
}

/// `POST /api/runs/:id/crew/messages` (operator-only, §4.2.3).
pub(super) async fn crew_send_message(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
    Json(req): Json<SendUserMessageReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    let (message, chain, invocations) =
        coord.send_user_message(req.to, req.body, req.reply_to, req.new_session)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "message": message,
            "chain": chain,
            "invocations": invocations,
        })),
    ))
}

#[derive(Debug, Deserialize)]
pub(super) struct CrewSayReq {
    #[serde(default)]
    to: Vec<String>,
    kind: CrewMessageKind,
    body: String,
    #[serde(default)]
    artifacts: Vec<String>,
}

/// `POST /api/runs/:id/crew/say` (scoped agent only, §4.2.3).
pub(super) async fn crew_say(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
    Json(req): Json<CrewSayReq>,
) -> Result<(StatusCode, Json<serde_json::Value>), CrewApiError> {
    let claims = require_crew_agent(&extensions)?;
    if claims.run_id != id {
        return Err(CrewApiError {
            status: StatusCode::FORBIDDEN,
            code: "run_mismatch",
            message: "agent token is bound to a different run".to_string(),
        });
    }
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    let res = coord.agent_say(&claims, req.to, req.kind, req.body, req.artifacts)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "message": res.message,
            "invocations": res.invocations,
            "ask_waits": res.ask_waits,
            "paused": res.paused,
            "chain_hops_used": res.chain_hops_used,
            "chain_hops_limit": res.chain_hops_limit,
        })),
    ))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CrewPublishQuery {
    name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// `POST /api/runs/:id/crew/publish` (scoped agent only, raw binary body <= 10 MiB, §4.2.3).
pub(super) async fn crew_publish(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Query(q): Query<CrewPublishQuery>,
    extensions: Extensions,
    body: Bytes,
) -> Result<(StatusCode, Json<serde_json::Value>), CrewApiError> {
    let claims = require_crew_agent(&extensions)?;
    if claims.run_id != id {
        return Err(CrewApiError {
            status: StatusCode::FORBIDDEN,
            code: "run_mismatch",
            message: "agent token is bound to a different run".to_string(),
        });
    }
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    let artifact = coord.publish_artifact(
        &claims,
        &q.name,
        q.kind.as_deref().unwrap_or("file"),
        q.description,
        &body,
    )?;
    Ok((StatusCode::CREATED, Json(json!({ "artifact": artifact }))))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CrewInvocationsQuery {
    #[serde(default)]
    after_seq: u64,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    member: Option<String>,
    #[serde(default)]
    chain_id: Option<String>,
}

/// `GET /api/runs/:id/crew/invocations` (§4.2.4).
pub(super) async fn crew_invocations(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Query(q): Query<CrewInvocationsQuery>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    let (m, _) = require_crew_coordinator(&state, &id)?;
    let limit = q.limit.unwrap_or(200).clamp(1, 500);
    let payload = m.emitter.read(|st| {
        let crew = st.crew.as_ref().expect("crew state");
        let filtered: Vec<_> = crew
            .invocations
            .iter()
            .filter(|inv| inv.seq > q.after_seq)
            .filter(|inv| q.member.as_deref().is_none_or(|mem| inv.member == mem))
            .filter(|inv| q.chain_id.as_deref().is_none_or(|cid| inv.chain_id == cid))
            .collect();
        let has_more = filtered.len() > limit;
        let page: Vec<_> = filtered.into_iter().take(limit).cloned().collect();
        let next_after_seq = page.last().map_or(q.after_seq, |i| i.seq);
        json!({
            "version": crew.version,
            "invocations": page,
            "has_more": has_more,
            "next_after_seq": next_after_seq,
        })
    });
    Ok(Json(payload))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct CrewArtifactsQuery {
    #[serde(default)]
    member: Option<String>,
    #[serde(default)]
    invocation: Option<String>,
    #[serde(default)]
    chain_id: Option<String>,
}

/// `GET /api/runs/:id/crew/artifacts` (§4.2.4).
pub(super) async fn crew_artifacts(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Query(q): Query<CrewArtifactsQuery>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    let (m, _) = require_crew_coordinator(&state, &id)?;
    let payload = m.emitter.read(|st| {
        let crew = st.crew.as_ref().expect("crew state");
        let chain_invs: Option<std::collections::HashSet<&str>> =
            q.chain_id.as_deref().map(|cid| {
                crew.invocations
                    .iter()
                    .filter(|i| i.chain_id == cid)
                    .map(|i| i.id.as_str())
                    .collect()
            });
        let mut arts: Vec<CrewArtifact> = crew
            .artifacts
            .values()
            .filter(|a| q.member.as_deref().is_none_or(|mem| a.member == mem))
            .filter(|a| {
                q.invocation
                    .as_deref()
                    .is_none_or(|inv| a.invocation_id == inv)
            })
            .filter(|a| {
                chain_invs
                    .as_ref()
                    .is_none_or(|set| set.contains(a.invocation_id.as_str()))
            })
            .cloned()
            .collect();
        // Newest first (§4.2.4).
        arts.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        json!({ "artifacts": arts })
    });
    Ok(Json(payload))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ArtifactDownloadQuery {
    #[serde(default)]
    download: Option<String>,
}

/// Validate a Crew artifact path against symlink escapes and directory traversal.
pub(crate) fn safe_crew_artifact_path(
    run_dir: &Path,
    rel_path: &str,
) -> Result<PathBuf, CrewApiError> {
    let bad = || CrewApiError {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_artifact_path",
        message: "invalid artifact path".to_string(),
    };
    if rel_path.is_empty() || rel_path.contains('\\') || rel_path.contains('\0') {
        return Err(bad());
    }
    let rel = Path::new(rel_path);
    if rel.is_absolute() {
        return Err(bad());
    }
    for comp in rel.components() {
        if !matches!(comp, std::path::Component::Normal(_)) {
            return Err(bad());
        }
    }
    let canonical_root = std::fs::canonicalize(run_dir).map_err(|e| CrewApiError {
        status: StatusCode::NOT_FOUND,
        code: "run_dir_missing",
        message: format!("run directory not found: {e}"),
    })?;
    let joined = run_dir.join(rel);
    // Reject if the target itself or any parent component beneath run_dir is a symlink.
    let mut cur = run_dir.to_path_buf();
    for comp in rel.components() {
        cur.push(comp);
        let lmeta = std::fs::symlink_metadata(&cur).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                CrewApiError {
                    status: StatusCode::NOT_FOUND,
                    code: "artifact_not_found",
                    message: "artifact file not found".to_string(),
                }
            } else {
                CrewApiError {
                    status: StatusCode::BAD_REQUEST,
                    code: "invalid_artifact_path",
                    message: format!("cannot inspect artifact path: {e}"),
                }
            }
        })?;
        if lmeta.file_type().is_symlink() {
            return Err(bad());
        }
    }
    let canonical = std::fs::canonicalize(&joined).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CrewApiError {
                status: StatusCode::NOT_FOUND,
                code: "artifact_not_found",
                message: "artifact file not found".to_string(),
            }
        } else {
            CrewApiError {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_artifact_path",
                message: format!("cannot resolve artifact path: {e}"),
            }
        }
    })?;
    if !canonical.starts_with(&canonical_root) {
        return Err(bad());
    }
    Ok(canonical)
}

/// `GET /api/runs/:id/crew/artifacts/:artifact_id?download=1` (§4.2.4).
pub(super) async fn crew_artifact_content(
    State(state): State<Arc<AppState>>,
    AxPath((id, artifact_id)): AxPath<(String, String)>,
    Query(q): Query<ArtifactDownloadQuery>,
) -> Result<Response, CrewApiError> {
    let (m, _) = require_crew_coordinator(&state, &id)?;
    let (run_dir, art): (PathBuf, CrewArtifact) = m.emitter.read(|st| {
        let crew = st.crew.as_ref().expect("crew state");
        let art = crew
            .artifacts
            .get(&artifact_id)
            .cloned()
            .ok_or_else(|| CrewApiError {
                status: StatusCode::NOT_FOUND,
                code: "artifact_not_found",
                message: format!("no artifact '{artifact_id}'"),
            })?;
        let run_dir = st.out_dir.clone().ok_or_else(|| CrewApiError {
            status: StatusCode::NOT_FOUND,
            code: "artifact_not_found",
            message: "artifact directory unavailable".to_string(),
        })?;
        Ok::<_, CrewApiError>((run_dir, art))
    })?;

    let path = safe_crew_artifact_path(&run_dir, &art.path)?;
    let mut open = tokio::fs::OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    open.custom_flags(libc::O_NOFOLLOW);
    let mut file = open.open(&path).await.map_err(|e| CrewApiError {
        status: if e.kind() == std::io::ErrorKind::NotFound {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        },
        code: "artifact_open_failed",
        message: format!("opening artifact file: {e}"),
    })?;
    let meta = file.metadata().await.map_err(|e| CrewApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "artifact_meta_failed",
        message: format!("reading artifact metadata: {e}"),
    })?;
    if !meta.is_file() {
        return Err(CrewApiError {
            status: StatusCode::BAD_REQUEST,
            code: "invalid_artifact_path",
            message: "artifact is not a regular file".to_string(),
        });
    }

    let mut first = vec![0u8; 64 * 1024];
    let first_n = file.read(&mut first).await.map_err(|e| CrewApiError {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        code: "artifact_read_failed",
        message: format!("reading artifact file: {e}"),
    })?;
    first.truncate(first_n);

    let safe_name: String = art
        .name
        .chars()
        .filter(|&c| c != '"' && c != '\r' && c != '\n' && c != '\\')
        .collect();
    let download = matches!(q.download.as_deref(), Some("1" | "true" | "yes"));
    let disposition = if download {
        format!("attachment; filename=\"{safe_name}\"")
    } else {
        format!("inline; filename=\"{safe_name}\"")
    };

    let stream = async_stream::stream! {
        if !first.is_empty() {
            yield Ok::<Vec<u8>, std::io::Error>(first);
        }
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => yield Ok::<Vec<u8>, std::io::Error>(buf[..n].to_vec()),
                Err(e) => {
                    yield Err(e);
                    break;
                }
            }
        }
    };

    Response::builder()
        .header(header::CONTENT_TYPE, art.mime)
        .header(header::CONTENT_DISPOSITION, disposition)
        .body(Body::from_stream(stream))
        .map_err(|e| CrewApiError {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "response_build_failed",
            message: format!("building artifact response: {e}"),
        })
}

#[derive(Debug, Deserialize)]
pub(super) struct PauseReq {
    paused: bool,
}

/// `POST /api/runs/:id/crew/pause` (operator-only, §4.2.5).
pub(super) async fn crew_pause(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
    Json(req): Json<PauseReq>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    let (auto_paused, resumed_invocations, version) = coord.set_paused(req.paused)?;
    Ok(Json(json!({
        "auto_paused": auto_paused,
        "resumed_invocations": resumed_invocations,
        "version": version,
    })))
}

/// `GET /api/runs/:id/crew/trunk` — operator/UI trunk summary for worktree mode.
pub(super) async fn crew_trunk(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    Ok(Json(coord.crew_trunk_status().await?))
}

/// `GET /api/runs/:id/crew/workspace` — shared/worktree mode plus migration warnings.
pub(super) async fn crew_workspace(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    Ok(Json(coord.crew_workspace_status().await?))
}

#[derive(Debug, Deserialize)]
pub(super) struct WorkspaceReq {
    workspace: CrewWorkspaceMode,
    #[serde(default)]
    abandon_trunk: bool,
}

/// `POST /api/runs/:id/crew/workspace` — operator-only idle-mode migration.
pub(super) async fn crew_set_workspace(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
    Json(req): Json<WorkspaceReq>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    Ok(Json(
        coord
            .set_crew_workspace(req.workspace, req.abandon_trunk)
            .await?,
    ))
}

/// `POST /api/runs/:id/crew/conflicts/:member/retry` — operator-authorized fix retry.
pub(super) async fn crew_retry_integration(
    State(state): State<Arc<AppState>>,
    AxPath((id, member)): AxPath<(String, String)>,
    extensions: Extensions,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    Ok(Json(coord.retry_integration_fix(&member)?))
}

/// `POST /api/runs/:id/crew/conflicts/:member/discard` — archive + reset member state.
pub(super) async fn crew_discard_integration(
    State(state): State<Arc<AppState>>,
    AxPath((id, member)): AxPath<(String, String)>,
    extensions: Extensions,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    Ok(Json(coord.discard_integration(&member).await?))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct LandReq {
    #[serde(default)]
    mode: Option<CrewLandMode>,
    #[serde(default)]
    message: Option<String>,
}

/// `POST /api/runs/:id/crew/land`: operator landing, or participant-side
/// checkpoint landing for a member explicitly present in `crew.land.members`.
pub(super) async fn crew_land(
    State(state): State<Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: Extensions,
    Json(req): Json<LandReq>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    match extensions.get::<super::auth::CallerIdentity>() {
        Some(super::auth::CallerIdentity::Agent(claims)) => Ok(Json(
            coord
                .agent_land_crew_trunk(claims, req.mode, req.message)
                .await?,
        )),
        _ => {
            require_operator(&extensions)?;
            Ok(Json(coord.land_crew_trunk(req.mode, req.message).await?))
        }
    }
}

/// `POST /api/runs/:id/crew/invocations/:inv_id/stop` (operator-only, §4.2.5).
pub(super) async fn crew_stop_invocation(
    State(state): State<Arc<AppState>>,
    AxPath((id, inv_id)): AxPath<(String, String)>,
    extensions: Extensions,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    let invocation = coord.stop_invocation(&inv_id)?;
    Ok(Json(json!({ "invocation": invocation })))
}

/// `POST /api/runs/:id/crew/chains/:chain_id/stop` (operator-only, §4.2.5).
pub(super) async fn crew_stop_chain(
    State(state): State<Arc<AppState>>,
    AxPath((id, chain_id)): AxPath<(String, String)>,
    extensions: Extensions,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    let (chain, stopped_invocations) = coord.stop_chain(&chain_id)?;
    Ok(Json(json!({
        "chain": chain,
        "stopped_invocations": stopped_invocations,
    })))
}

/// `POST /api/runs/:id/crew/members/:member/reset-session` (operator-only, §4.2.5).
pub(super) async fn crew_reset_session(
    State(state): State<Arc<AppState>>,
    AxPath((id, member)): AxPath<(String, String)>,
    extensions: Extensions,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (_, coord) = require_crew_coordinator(&state, &id)?;
    coord.reset_member_session(&member)?;
    Ok(Json(json!({
        "member": member,
        "session_cleared": true,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RetryInvocationReq {
    /// Optional harness override; absent keeps the member's current harness.
    #[serde(default)]
    harness: Option<String>,
    /// Optional model override; absent keeps the current model, `null` clears it.
    #[serde(default, deserialize_with = "double_option_string")]
    model: Option<Option<String>>,
}

fn double_option_string<'de, D>(d: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(d).map(Some)
}

/// `POST /api/runs/:id/crew/invocations/:inv_id/retry` (operator-only).
/// Re-arms a failed invocation with its original trigger message, chain and
/// ask linkage; optional `harness`/`model` in the body swap the member's pair
/// first (crew failover after provider quota/account failures).
pub(super) async fn crew_retry_invocation(
    State(state): State<Arc<AppState>>,
    AxPath((id, inv_id)): AxPath<(String, String)>,
    extensions: Extensions,
    body: Option<Json<RetryInvocationReq>>,
) -> Result<Json<serde_json::Value>, CrewApiError> {
    require_operator(&extensions)?;
    let (m, coord) = require_crew_coordinator(&state, &id)?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let pair = if req.harness.is_none() && req.model.is_none() {
        None
    } else {
        Some(crate::crew::scheduler::CrewRetryPair {
            harness: req.harness,
            model: req.model,
        })
    };
    let pair_changed = pair.is_some();
    let invocation = coord.retry_invocation(&inv_id, pair)?;
    if pair_changed {
        super::control::persist_task_edit_flow(&m, "crew invocation retry");
    }
    Ok(Json(json!({ "invocation": invocation })))
}
