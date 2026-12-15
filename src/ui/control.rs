use super::*;
use crate::runner::{rerunnable, NodeAction};

/// A boot request: a flow file path plus optional `--input` overrides.
#[derive(Deserialize)]
pub(super) struct BootReq {
    pub(super) path: String,
    #[serde(default)]
    pub(super) inputs: HashMap<String, String>,
}

#[derive(Deserialize)]
pub(super) struct AnswerReq {
    node: String,
    text: String,
    question_id: Option<usize>,
    /// The live canvas graph, sent with the answer so the planner's next turn
    /// sees what the operator actually has on the board (positions are UI-only
    /// and stripped; deps and leaf params are what the model must build on).
    #[serde(default)]
    graph: Option<serde_json::Value>,
}

#[derive(Deserialize)]
pub(super) struct SteerReq {
    attached_run: Option<String>,
    node: String,
    text: String,
    /// The live canvas graph, sent with the next turn so the planner builds on
    /// the operator's edits (a moved node, a changed model, a hand-wired dep)
    /// instead of the graph still held in the session.
    #[serde(default)]
    graph: Option<serde_json::Value>,
}

#[derive(Deserialize)]
pub(super) struct RerunReq {
    pub(super) node: String,
    /// Optional corrected task spec from the canvas ("rerun with fix"): the
    /// node re-runs with these leaf fields instead of the boot-time ones, so
    /// e.g. a typo'd model name is fixed in Config and the rerun actually uses
    /// the correction. Validated by [`validate_task_edit`] before applying.
    #[serde(default)]
    pub(super) task: Option<serde_json::Value>,
}

/// Validate an operator task edit arriving with a rerun: id and topology must
/// stay identical (edges are the plan; changing them mid-run is a new run),
/// the prompt may not be emptied, and the harness/model pair must resolve.
/// Everything else (model, in, out, cwd, timeout, args, env, optional) is a
/// legal correction.
pub(super) fn validate_task_edit(
    node: &str,
    existing: &Task,
    incoming: &Task,
    flow: &Flow,
) -> Result<(), String> {
    if incoming.id.trim() != node {
        return Err(format!(
            "task id '{}' does not match the re-run node '{node}'",
            incoming.id
        ));
    }
    // Empty `in` is allowed when deps feed the prompt (edge-carried data);
    // an edit must still keep the node able to produce a prompt at all.
    if incoming.in_field.trim().is_empty() && incoming.depends_on.is_empty() {
        return Err(format!(
            "task '{node}': prompt (in) is empty (and no dependencies feed it)"
        ));
    }
    // Effective deps must not move: explicit depends_on plus the ${steps…}
    // references (the save path auto-wires the same refs into edges).
    let mut deps: std::collections::BTreeSet<String> =
        incoming.depends_on.iter().cloned().collect();
    for r in step_refs(&incoming.in_field)
        .into_iter()
        .chain(step_refs(incoming.out.as_deref().unwrap_or("")))
    {
        deps.insert(r);
    }
    let existing_deps: std::collections::BTreeSet<String> =
        existing.depends_on.iter().cloned().collect();
    if deps != existing_deps {
        return Err(format!(
            "task '{node}': changing dependencies on a live run is not supported — save it as a new flow instead"
        ));
    }
    // Resolve against the run's own harness table: a custom harness defined
    // in the flow is a legal fix (e.g. pointing a task at a working command),
    // and the model-support rule is the same one boot enforces.
    if let Some(error) = missing_task_harness(incoming) {
        return Err(error);
    }
    let conn = crate::connectors::resolve(&incoming.harness, flow.harnesses.get(&incoming.harness))
        .map_err(|e| format!("task '{node}': {e:#}"))?;
    if incoming.model.is_some() && !conn.supports_model {
        return Err(format!(
            "task '{node}': harness '{}' cannot set a model per run",
            incoming.harness
        ));
    }
    Ok(())
}

/// Filesystem-safe run-id slug from a flow name.
pub(super) fn slug(name: &str) -> String {
    let mut s = String::with_capacity(name.len());
    for c in name.chars() {
        s.push(if c.is_ascii_alphanumeric() {
            c.to_ascii_lowercase()
        } else {
            '-'
        });
    }
    let s = s.trim_matches('-').to_string();
    if s.is_empty() {
        "run".to_string()
    } else {
        s
    }
}

pub(super) fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub(super) async fn steer(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<SteerReq>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    // Gate on status so a node cannot be steered mid-flight; the tracked engine
    // also refuses without a session, but this makes the intent explicit.
    // A Waiting node is not steered — it is ANSWERED (the parked watchdog
    // loop resumes the session itself; /steer would double-drive it).
    let status = m.emitter.snapshot().nodes.get(&req.node).map(|n| n.status);
    match status {
        Some(TaskStatus::Done) => {}
        // A stopped node keeps its session handle (D12): steering it resumes
        // that session. One stopped before it ever ran has no session — the
        // steer would die inside the worker AFTER the claim flipped the node
        // to Queued, so refuse here instead.
        Some(TaskStatus::Stopped)
            if m.emitter.snapshot().nodes.get(&req.node).is_some_and(|n| n.session.is_some()) => {}
        Some(TaskStatus::Waiting) => {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!(
                    "node '{}' is waiting for an answer to its question — use POST /api/runs/:id/answer",
                    req.node
                ),
            ))
        }
        Some(other) => {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("node '{}' is {}, not steerable", req.node, other.label()),
            ))
        }
        None => return Err(ApiError(StatusCode::NOT_FOUND, format!("no node '{}'", req.node))),
    }
    if req.text.trim().is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "empty message".into()));
    }

    let context = planner_run_context(&state, req.attached_run.as_deref())?;
    let emitter = m.emitter.clone();
    let claim = m
        .tracked
        .claim_manual(&emitter, &req.node, NodeAction::Steer)
        .map_err(|e| ApiError(StatusCode::CONFLICT, e.to_string()))?;
    let ack = emitter.snapshot();
    // Tracked as a driver so a console shutdown waits for it to settle. The
    // worker itself always releases the claim (panic included).
    state.spawn_driver(async move {
        if let Err(e) = m
            .tracked
            .steer_claimed(&emitter, claim, &req.text, req.graph, &context)
            .await
        {
            eprintln!("steer '{}' failed: {e:#}", req.node);
        }
    });
    Ok(Json(ack))
}

/// Answer a parked (`Waiting`) node: the watchdog parked it on an `ASK:`
/// question; this records the human turn and wakes the parked exec, which
/// resumes the same session with the text and finishes the node.
pub(super) async fn answer(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<AnswerReq>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    if req.text.trim().is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "empty answer".into()));
    }
    m.tracked
        .answer_question(&m.emitter, &req.node, req.question_id, &req.text, req.graph)
        .map_err(|e| ApiError(StatusCode::CONFLICT, format!("{e:#}")))?;
    Ok(Json(m.emitter.snapshot()))
}

pub(super) async fn rerun(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<RerunReq>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    let prev = m.emitter.snapshot().nodes.get(&req.node).map(|n| n.status);
    match prev {
        Some(s) if rerunnable(s) => {}
        Some(other) => {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("node '{}' is {}, not re-runnable", req.node, other.label()),
            ))
        }
        None => {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                format!("no node '{}'", req.node),
            ))
        }
    }

    // A rerun may carry the corrected task from the canvas. Validate against
    // the run's current spec BEFORE claiming the node — this is pure reading,
    // so a rejected edit leaves everything untouched and the error names the
    // reason.
    let incoming: Option<crate::config::Task> = match &req.task {
        None => None,
        Some(tval) => {
            let mut incoming: crate::config::Task =
                serde_json::from_value(tval.clone()).map_err(|e| {
                    ApiError(StatusCode::BAD_REQUEST, format!("invalid task spec: {e}"))
                })?;
            crate::husky::expand_tasks(std::slice::from_mut(&mut incoming))
                .map_err(|errors| ApiError(StatusCode::BAD_REQUEST, errors.join("; ")))?;
            let existing = m.tracked.task(&req.node).ok_or_else(|| {
                ApiError(StatusCode::NOT_FOUND, format!("no node '{}'", req.node))
            })?;
            validate_task_edit(&req.node, &existing, &incoming, &m.tracked.flow)
                .map_err(|msg| ApiError(StatusCode::BAD_REQUEST, msg))?;
            Some(incoming)
        }
    };

    let emitter = m.emitter.clone();
    let claim = m
        .tracked
        .claim_manual(&emitter, &req.node, NodeAction::Rerun)
        .map_err(|e| ApiError(StatusCode::CONFLICT, e.to_string()))?;

    // Claim won: only now apply the spec mutation. The in-memory parts are
    // infallible here (the edit was validated above); persistence is
    // best-effort and logged, never swallowed — the in-memory rerun must not
    // hinge on a disk write succeeding.
    if let Some(incoming) = incoming {
        m.tracked.override_task(incoming.clone());
        // Keep the observable meta honest (the Chat head shows harness·model).
        m.emitter.mutate(|st| {
            if let Some(n) = st.nodes.get_mut(&req.node) {
                n.harness = incoming.harness.clone();
                n.model = incoming.model.clone();
                n.optional = incoming.optional;
                n.permission_mode = incoming.permission_mode.or(m.tracked.flow.permission_mode);
            }
        });
        // Persist the corrected flow so a server restart doesn't lose the fix.
        // Two homes are zori's own to rewrite: the builder's dir, and the run's
        // graph file (`<run>/flow.yml`, where a live-edited graph persists).
        // Anything else — a repo example the run was booted from — stays
        // untouched: rewriting an arbitrary path from a live run would be a
        // surprise write. (The run-owned file used to be skipped too, so a
        // patched run's Brief cwd edit reached the process but evaporated on
        // restart; handoff from the client review, 2026-11-28.)
        let snap = m.emitter.snapshot();
        let within = |root: &Path| {
            snap.flow_path
                .canonicalize()
                .ok()
                .zip(root.canonicalize().ok())
                .is_some_and(|(f, r)| f.starts_with(&r))
        };
        let ours = within(&state.flows_root) || snap.out_dir.as_deref().is_some_and(within);
        if ours {
            let flow = m.tracked.effective_flow();
            let persisted = if snap.out_dir.as_deref().is_some_and(within) {
                run_flow_yaml(&flow)
            } else {
                spec_to_yaml(&flow)
            }
            .map_err(|e| format!("serializing flow: {}", e.1))
            .and_then(|yaml| {
                std::fs::write(&snap.flow_path, yaml)
                    .map_err(|e| format!("writing {}: {e}", snap.flow_path.display()))
            });
            if let Err(e) = persisted {
                eprintln!("warning: rerun '{id}' could not persist the flow fix: {e}");
            }
        }
    }

    let ack = emitter.snapshot();
    // Tracked as a driver so a console shutdown waits for it to settle.
    state.spawn_driver(async move {
        if let Err(e) = m.tracked.rerun_claimed(&emitter, claim).await {
            eprintln!("rerun '{}' failed: {e:#}", req.node);
        }
    });
    Ok(Json(ack))
}

pub(super) async fn rerun_stale(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    let epoch = m.tracked.epoch();
    let ack = m.emitter.snapshot();
    // Tracked as a driver so a console shutdown waits for the sweep; each
    // node it claims settles through the same worker path as a manual rerun.
    state.spawn_driver(async move {
        m.tracked.rerun_stale_at_epoch(&m.emitter, epoch).await;
    });
    Ok(Json(ack))
}

/// A stop request: `{ "node": "x" }` stops just that node; `{}` stops the
/// whole run (D12).
#[derive(Deserialize)]
pub(super) struct StopReq {
    #[serde(default)]
    node: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SpawnReq {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    husky: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(rename = "task")]
    task_text: String,
    #[serde(default)]
    out: Option<String>,
    #[serde(default)]
    after: Vec<String>,
    #[serde(default)]
    reviews: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    permission_mode: Option<crate::config::PermissionMode>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VerdictReq {
    verdict: crate::state::VerdictKind,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    findings: Vec<crate::state::ReviewFinding>,
    #[serde(default)]
    next_task: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ActionDecisionReq {
    #[serde(default)]
    resolution: Option<String>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

fn caller_agent(extensions: &axum::http::Extensions) -> Option<&crate::control::AgentClaims> {
    match extensions.get::<super::auth::CallerIdentity>() {
        Some(super::auth::CallerIdentity::Agent(claims)) => Some(claims),
        _ => None,
    }
}

fn orchestration_error(error: crate::runner::OrchestrationError) -> ApiError {
    let status = if error.conflict {
        StatusCode::CONFLICT
    } else {
        StatusCode::BAD_REQUEST
    };
    ApiError(status, error.to_string())
}

fn generated_spawn_id(m: &RunHandle, req: &SpawnReq) -> String {
    let raw = req
        .id
        .clone()
        .or_else(|| req.husky.clone())
        .or_else(|| req.harness.clone())
        .unwrap_or_else(|| "spawn".to_string());
    let mut base: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    base = base.trim_matches('-').to_string();
    if base.is_empty() {
        base = "spawn".to_string();
    }
    if let Some(explicit) = req.id.as_ref() {
        return explicit.trim().to_string();
    }
    let existing: std::collections::HashSet<String> =
        m.tracked.tasks().into_iter().map(|t| t.id).collect();
    if !existing.contains(&base) {
        return base;
    }
    for n in 2..=9999 {
        let candidate = format!("{base}-{n}");
        if !existing.contains(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", epoch_secs())
}

fn spawn_task_from_request(
    m: &RunHandle,
    claims: Option<&crate::control::AgentClaims>,
    req: &SpawnReq,
) -> Result<Task, ApiError> {
    if req.task_text.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "spawn task text is empty".into(),
        ));
    }
    let flow = m.tracked.effective_flow();
    let orch = crate::config::ResolvedOrchestration::from_flow(&flow);
    let caller_id = claims.map(|c| c.node_id.as_str());
    let mut after: Vec<String> = req.after.clone();
    if after.is_empty() {
        if let Some(caller) = caller_id {
            after.push(caller.to_string());
        }
    }
    for dep in &mut after {
        if dep == "self" {
            let Some(caller) = caller_id else {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "the 'self' alias is only available to an agent caller".into(),
                ));
            };
            *dep = caller.to_string();
        }
    }
    let mut reviews = req.reviews.clone();
    if reviews.as_deref() == Some("self") {
        let Some(caller) = caller_id else {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "the 'self' alias is only available to an agent caller".into(),
            ));
        };
        reviews = Some(caller.to_string());
    }
    if let Some(target) = reviews.as_ref() {
        if !after.iter().any(|d| d == target) {
            after.push(target.clone());
        }
    }
    let mut seen_after = std::collections::HashSet::new();
    after.retain(|dep| seen_after.insert(dep.clone()));
    let mut permission_mode = req.permission_mode;

    if let Some(claims) = claims {
        if !orch.allowed_huskies.is_empty() {
            let Some(husky) = req.husky.as_ref() else {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    "orchestration.allowed_huskies is set: spawn requires an allowed --husky"
                        .into(),
                ));
            };
            if !orch.allowed_huskies.iter().any(|h| h == husky) {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    format!("husky '{husky}' is not in orchestration.allowed_huskies"),
                ));
            }
        }
        if let Some(husky_name) = req.husky.as_ref() {
            let table = crate::husky::effective(crate::fleet::load_all().huskies);
            let Some(husky) = table.get(husky_name) else {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    format!("unknown husky '{husky_name}'"),
                ));
            };
            if let (Some(fixed), Some(requested)) = (&husky.harness, &req.harness) {
                if fixed != requested {
                    return Err(ApiError(
                        StatusCode::FORBIDDEN,
                        format!("husky '{husky_name}' fixes harness '{fixed}'; overriding it is forbidden"),
                    ));
                }
            }
            if let (Some(fixed), Some(requested)) = (&husky.model, &req.model) {
                if fixed != requested {
                    return Err(ApiError(
                        StatusCode::FORBIDDEN,
                        format!("husky '{husky_name}' fixes model '{fixed}'; overriding it is forbidden"),
                    ));
                }
            }
        }
        // Permission non-escalation: the child may ask for less privilege,
        // never more than the effective mode of the node minting the request.
        let caller_effective = m
            .tracked
            .task(&claims.node_id)
            .and_then(|task| crate::runner::effective_permission_mode(&flow, &task))
            .unwrap_or(crate::config::PermissionMode::Bypass);
        if let Some(requested) = req.permission_mode {
            if requested.privilege_rank() > caller_effective.privilege_rank() {
                return Err(ApiError(
                    StatusCode::FORBIDDEN,
                    format!(
                        "spawn cannot escalate permission_mode from {} to {}",
                        caller_effective.as_str(),
                        requested.as_str()
                    ),
                ));
            }
        } else {
            // An omitted mode is not neutral: harnesses otherwise fall back to
            // their own default (normally bypass). Clamp the implicit mode to
            // the caller's privilege so omission cannot silently escalate.
            let implicit = flow
                .permission_mode
                .unwrap_or(crate::config::PermissionMode::Bypass);
            if implicit.privilege_rank() > caller_effective.privilege_rank() {
                permission_mode = Some(caller_effective);
            }
        }
    }

    let id = generated_spawn_id(m, req);
    let mut task = Task {
        id,
        harness: req.harness.clone().unwrap_or_default(),
        husky: req.husky.clone(),
        view: None,
        model: req.model.clone(),
        in_field: req.task_text.clone(),
        out: req.out.clone(),
        depends_on: after,
        spawned_by: caller_id.map(str::to_string),
        reviews,
        continues: None,
        optional: false,
        cwd: None,
        workspace: None,
        permission_mode,
        check: None,
        timeout_secs: None,
        args: Vec::new(),
        env: Default::default(),
        pos: None,
        chat: None,
        watchdog: None,
        skills: req.skills.clone(),
        team_context: None,
    };
    crate::husky::expand_tasks(std::slice::from_mut(&mut task))
        .map_err(|errors| ApiError(StatusCode::BAD_REQUEST, errors.join("; ")))?;
    if task.harness.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "spawn requires --harness or a husky that supplies one".into(),
        ));
    }
    if orch.mode != crate::config::OrchestrationMode::Manual
        && !flow.skills.iter().any(|s| s == "zori-team")
        && !task.skills.iter().any(|s| s == "zori-team")
    {
        task.skills.push("zori-team".to_string());
    }
    let conn = crate::connectors::resolve(&task.harness, flow.harnesses.get(&task.harness))
        .map_err(|e| {
            ApiError(
                StatusCode::BAD_REQUEST,
                format!("unknown harness '{}': {e:#}", task.harness),
            )
        })?;
    if !(conn.is_agent || conn.id == "echo") {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("harness '{}' is not an agent harness", conn.id),
        ));
    }
    if task.model.is_some() && !conn.supports_model {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("harness '{}' cannot set a model per run", conn.id),
        ));
    }
    if let Some(error) = missing_task_harness(&task) {
        return Err(ApiError(StatusCode::BAD_REQUEST, error));
    }
    let resolver = crate::skills::Resolver::for_flow(&flow);
    let skill_names = crate::skills::effective(&flow, &task);
    resolver
        .sections(&skill_names)
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(task)
}

/// Persist a graph mutation and launch each newly added node through the
/// server-wide driver registry. Every dynamic topology admission uses this
/// one path so shutdown waits for exactly the same workers as boot-time nodes.
pub(super) fn launch_added_nodes(
    state: &std::sync::Arc<AppState>,
    m: &RunHandle,
    epoch: u64,
    added: Vec<String>,
) {
    if added.is_empty() {
        return;
    }
    persist_run_flow(m);
    for node in added {
        let (tracked, emitter) = (m.tracked.clone(), m.emitter.clone());
        state.spawn_driver(async move { tracked.launch_at_epoch(&emitter, &node, epoch).await });
    }
}

/// Cancel every unresolved orchestration action when a run is stopped or the
/// console shuts down. The action log remains visible as provenance, but no
/// approval can resurrect work after the owning run was interrupted.
pub(super) fn cancel_pending_actions(emitter: &Emitter, resolution: &str) {
    let now = epoch_secs();
    emitter.mutate(|st| {
        for action in &mut st.pending_actions {
            if action.is_pending() {
                action.status = crate::state::PendingActionStatus::Cancelled;
                action.resolved_at = Some(now);
                action.resolution = Some(resolution.to_string());
            }
        }
    });
}

/// Signal the workers to stop. They kill any child groups and settle
/// `Stopped` while keeping available session handles. Pending workers
/// can settle before their dependencies finish.
pub(super) async fn stop(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<StopReq>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    match req.node {
        None => {
            m.tracked.stop_run();
            cancel_pending_actions(&m.emitter, "run stopped");
        }
        Some(node) => {
            let status = m.emitter.snapshot().nodes.get(&node).map(|n| n.status);
            match status {
                Some(s) if !s.is_terminal() => m
                    .tracked
                    .request_node_stop(&m.emitter, &node)
                    .map_err(|e| ApiError(StatusCode::CONFLICT, e.to_string()))?,
                Some(other) => {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        format!("node '{node}' is {}, nothing to stop", other.label()),
                    ))
                }
                None => return Err(ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'"))),
            }
        }
    }
    Ok(Json(m.emitter.snapshot()))
}

/// Edit a live run's graph (D12 as amended): add nodes, wire/unwire, remove,
/// move. Added nodes launch as soon as their inputs settle. The run's flow is
/// written to `<run dir>/flow.yml` (never back into a saved pipeline), so a
/// restart reloads the edited graph.
pub(super) async fn patch_graph(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(mut patch): Json<crate::runner::GraphPatch>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    if m.emitter.snapshot().is_chat {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "a planner chat has no editable graph".into(),
        ));
    }
    crate::husky::expand_tasks(&mut patch.add)
        .map_err(|errors| ApiError(StatusCode::BAD_REQUEST, errors.join("; ")))?;
    if let Some(error) = patch.add.iter().find_map(missing_task_harness) {
        return Err(ApiError(StatusCode::BAD_REQUEST, error));
    }
    let epoch = m.tracked.epoch();
    let added = m
        .tracked
        .apply_patch(&m.emitter, &patch)
        .map_err(|msg| ApiError(StatusCode::CONFLICT, msg))?;
    if !patch.is_empty() {
        persist_run_flow(&m);
    }
    launch_added_nodes(&state, &m, epoch, added);
    Ok(Json(m.emitter.snapshot()))
}

/// Narrow dynamic-graph mutation available to scoped agents: propose or
/// commit exactly one new node. Unlike raw `/patch`, this request carries no
/// argv/env/cwd/workspace escape hatches and every guardrail is re-checked in
/// the runner's admission critical section.
pub(super) async fn spawn_node(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: axum::http::Extensions,
    Json(req): Json<SpawnReq>,
) -> Result<axum::response::Response, ApiError> {
    let m = lookup(&state, &id)?;
    let snap = m.emitter.snapshot();
    if snap.is_chat {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "a planner chat has no orchestration graph".into(),
        ));
    }
    let claims = caller_agent(&extensions).cloned();
    let caller = if let Some(claims) = claims.as_ref() {
        let orch = crate::config::ResolvedOrchestration::from_flow(&m.tracked.flow);
        if orch.mode == crate::config::OrchestrationMode::Manual {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "orchestration mode is manual".into(),
            ));
        }
        if !snap.nodes.contains_key(&claims.node_id) {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                format!("calling node '{}' is not part of this run", claims.node_id),
            ));
        }
        crate::runner::OrchestrationCaller::Agent {
            node_id: &claims.node_id,
        }
    } else {
        crate::runner::OrchestrationCaller::Operator
    };
    let task = spawn_task_from_request(&m, claims.as_ref(), &req)?;
    let epoch = m.tracked.epoch();
    let outcome = m
        .tracked
        .orchestrated_spawn(&m.emitter, caller, task, req.reason.clone())
        .map_err(orchestration_error)?;
    if let Some(action) = outcome.action {
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "pending_approval",
                "action_id": action.id,
                "run_id": id,
                "node_id": outcome.node_id,
                "depth": outcome.depth,
                "held_downstream": outcome.held_downstream,
                "action": action,
            })),
        )
            .into_response());
    }
    launch_added_nodes(&state, &m, epoch, outcome.added.clone());
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "status": "spawned",
            "run_id": id,
            "node_id": outcome.node_id,
            "depth": outcome.depth,
            "held_downstream": outcome.held_downstream,
            "state": m.emitter.snapshot(),
        })),
    )
        .into_response())
}

/// Submit the formal review verdict of the authenticated reviewer node. The
/// reviewer identity comes exclusively from the bearer token claims — never
/// from the JSON body — so one node cannot forge another node's verdict.
pub(super) async fn submit_verdict(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: axum::http::Extensions,
    Json(req): Json<VerdictReq>,
) -> Result<axum::response::Response, ApiError> {
    let m = lookup(&state, &id)?;
    let Some(claims) = caller_agent(&extensions).cloned() else {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "verdict submission requires a scoped agent token".into(),
        ));
    };
    let orch = crate::config::ResolvedOrchestration::from_flow(&m.tracked.flow);
    if orch.mode == crate::config::OrchestrationMode::Manual {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "orchestration mode is manual".into(),
        ));
    }
    let epoch = m.tracked.epoch();
    let outcome = m
        .tracked
        .submit_verdict(
            &m.emitter,
            &claims.node_id,
            req.target.as_deref(),
            req.verdict,
            req.summary,
            req.findings,
            req.next_task,
            crate::runner::OrchestrationCaller::Agent {
                node_id: &claims.node_id,
            },
        )
        .map_err(orchestration_error)?;
    if !outcome.added.is_empty() {
        launch_added_nodes(&state, &m, epoch, outcome.added.clone());
    }
    let state_now = m.emitter.snapshot();
    if outcome.verdict.verdict == crate::state::VerdictKind::Approved {
        return Ok(Json(json!({
            "status": "approved",
            "verdict": outcome.verdict,
            "state": state_now,
        }))
        .into_response());
    }
    if outcome.escalated {
        let proposed = outcome.action.as_ref().and_then(|a| match &a.payload {
            crate::state::PendingActionKind::ReviewEscalation { proposed_tasks, .. } => Some(
                proposed_tasks
                    .iter()
                    .map(|t| t.id.clone())
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        });
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "escalated",
                "action_id": outcome.action.as_ref().map(|a| a.id.clone()),
                "reason": outcome.escalation_reason,
                "proposed_nodes": proposed,
                "held_downstream": outcome.held_downstream,
                "verdict": outcome.verdict,
                "action": outcome.action,
                "state": state_now,
            })),
        )
            .into_response());
    }
    if let Some(action) = outcome.action {
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "pending_approval",
                "action_id": action.id,
                "proposed_nodes": match &action.payload {
                    crate::state::PendingActionKind::FeedbackIteration { tasks, .. } => {
                        tasks.iter().map(|t| t.id.clone()).collect::<Vec<_>>()
                    }
                    _ => Vec::new(),
                },
                "held_downstream": outcome.held_downstream,
                "verdict": outcome.verdict,
                "action": action,
                "state": state_now,
            })),
        )
            .into_response());
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "status": "iteration_spawned",
            "spawned_nodes": outcome.spawned_nodes,
            "held_downstream": outcome.held_downstream,
            "verdict": outcome.verdict,
            "state": state_now,
        })),
    )
        .into_response())
}

pub(super) async fn list_actions(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<Json<Vec<crate::state::PendingAction>>, ApiError> {
    let m = lookup(&state, &id)?;
    Ok(Json(m.emitter.snapshot().pending_actions))
}

pub(super) async fn approve_action(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, action_id)): AxPath<(String, String)>,
    Json(req): Json<ActionDecisionReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let epoch = m.tracked.epoch();
    let outcome = m
        .tracked
        .approve_action(
            &m.emitter,
            &action_id,
            req.resolution.as_deref(),
            req.note.as_deref(),
        )
        .map_err(orchestration_error)?;
    launch_added_nodes(&state, &m, epoch, outcome.added);
    let snap = m.emitter.snapshot();
    let action = snap
        .pending_actions
        .iter()
        .find(|a| a.id == action_id)
        .cloned()
        .unwrap_or(outcome.action);
    Ok(Json(json!({
        "status": "approved",
        "action": action,
        "state": snap,
    })))
}

pub(super) async fn reject_action(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, action_id)): AxPath<(String, String)>,
    Json(req): Json<ActionDecisionReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let outcome = m
        .tracked
        .reject_action(
            &m.emitter,
            &action_id,
            req.reason.as_deref().or(req.note.as_deref()),
        )
        .map_err(orchestration_error)?;
    let snap = m.emitter.snapshot();
    let action = snap
        .pending_actions
        .iter()
        .find(|a| a.id == action_id)
        .cloned()
        .unwrap_or(outcome.action);
    Ok(Json(json!({
        "status": "rejected",
        "action": action,
        "state": snap,
    })))
}

/// The run's flow as it runs now (boot spec plus edits and fixes).
pub(super) async fn run_flow(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<Json<Flow>, ApiError> {
    Ok(Json(lookup(&state, &id)?.tracked.effective_flow()))
}

/// The live situational context for one node, built server-side so its goal
/// uses the run's effective inputs rather than only the reusable flow spec.
pub(super) async fn team_context(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, node)): AxPath<(String, String)>,
) -> Result<Json<crate::team::TeamContext>, ApiError> {
    let m = lookup(&state, &id)?;
    let snap = m.emitter.snapshot();
    let flow = crate::team::with_runtime_inputs(&m.tracked.effective_flow(), &m.tracked.inputs);
    crate::team::build_team_context(&snap, &flow, &node, None)
        .map(Json)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")))
}

fn run_flow_yaml(flow: &Flow) -> Result<String, ApiError> {
    if flow.tasks.iter().all(|task| task.husky.is_none()) {
        return spec_to_yaml(flow);
    }
    let mut flow = flow.clone();
    merge_ref_deps(&mut flow);
    crate::husky::snapshot_yaml(&flow).map_err(|e| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serialising flow: {e}"),
        )
    })
}

fn persist_run_flow(m: &RunHandle) {
    let Some(dir) = m.emitter.snapshot().out_dir else {
        return;
    };
    let path = dir.join("flow.yml");
    let written = run_flow_yaml(&m.tracked.effective_flow())
        .map_err(|e| e.1)
        .and_then(|yaml| {
            std::fs::write(&path, yaml).map_err(|e| format!("writing {}: {e}", path.display()))
        });
    match written {
        Ok(()) => m.emitter.mutate(|st| st.flow_path = path.clone()),
        Err(e) => eprintln!("warning: could not persist the edited graph: {e}"),
    }
}

// --------------------------------------------------------------------------
// Flow builder
// --------------------------------------------------------------------------
//
// The "Build" tab of the SPA lets the operator click a pipeline together
// instead of hand-writing YAML. The browser holds an editable spec (a JSON
// mirror of `Flow`); the server is the single authority on validity: the same
// code path (`plan` + `connectors::resolve`) that a real run will use decides
// here whether the spec is runnable, so the builder can never save a flow the
// runner would reject.

// --------------------------------------------------------------------------
// Boot / persistence helpers
// --------------------------------------------------------------------------

/// Parse flow text, mint a run id, register it, spawn its execution and its
/// persistence writer. Returns the new `run_id`.
pub(super) async fn boot_flow(
    state: std::sync::Arc<AppState>,
    flow_text: &str,
    flow_path: Option<PathBuf>,
    extra_inputs: Vec<(String, String)>,
    focus: Option<&str>,
) -> anyhow::Result<String> {
    use anyhow::Context;
    anyhow::ensure!(
        !state.shutdown.is_fired(),
        "console is shutting down; not booting a new run"
    );
    let mut flow: Flow = serde_yaml::from_str(flow_text).context("parsing flow YAML")?;
    crate::husky::expand(&mut flow).map_err(|errors| anyhow::anyhow!(errors.join("; ")))?;
    validate_harness_presence(&flow)?;
    let full_plan = plan(&flow)?;

    // A focused run (the canvas ▶ button's first launch) executes only one
    // node's upstream closure: the node plus everything it, transitively,
    // depends on. `TrackedRun` still carries the FULL flow — so a later rerun
    // of any node resolves its task and persists `effective_flow` without
    // clobbering nodes this run never touched — while its *plan* and the
    // registered `RunState` nodes are restricted to the closure. The
    // restriction is what lets a focused run reach `Completed`: the emitter
    // recomputes status on every mutation and only calls a run done when
    // *every registered node* is terminal, so the untouched nodes must not be
    // registered (they would sit `Pending` and keep the run `Running`
    // forever). The canvas still draws the whole graph, because it lays out
    // the flow file at `snap.flow_path`, independently of registered nodes.
    let closure: Option<std::collections::HashSet<String>> = match focus {
        None => None,
        Some(id) => Some(upstream_closure(&flow, id).map_err(anyhow::Error::msg)?),
    };
    let run_plan = match &closure {
        None => full_plan.clone(),
        Some(set) => {
            let levels: Vec<Vec<String>> = full_plan
                .levels
                .iter()
                .map(|l| -> Vec<String> {
                    l.iter().filter(|x| set.contains(*x)).cloned().collect()
                })
                .filter(|l| !l.is_empty())
                .collect();
            crate::dag::ExecutionPlan { levels }
        }
    };

    // Gate here, not in the handlers: every boot path comes through this
    // function — the initial flow at startup, /api/runs booting a saved file,
    // and /api/flows/boot from a builder spec. A flow whose ${inputs.k} nothing
    // supplies produces a run in which every task using it dies with `unknown
    // reference` (the lost-inputs bug); the runner would fail them anyway, so
    // refusing before the run exists is free and leaves no half-dead run. A
    // focused run only checks the nodes it will actually execute.
    let given: Vec<String> = extra_inputs.iter().map(|(k, _)| k.clone()).collect();
    let missing = match &closure {
        None => missing_inputs(&flow, &given),
        Some(set) => missing_inputs_filtered(&flow, &given, Some(set)),
    };
    if !missing.is_empty() {
        anyhow::bail!("{}", missing_inputs_error(&missing));
    }

    // Millisecond, process-monotonic ids: whole-second stamps collided for
    // back-to-back boots, and the run dir name must be unique.
    // Review M9: the id is only process-monotonic, so a second zori process
    // (or a crash-recovery boot beside a live one) could mint the same id and
    // the two would silently share one run dir. reserve_run_dir claims the
    // folder with create_dir; a loser lands on `<id>-2` and the run keeps
    // that effective id everywhere below.
    let wanted = crate::artifacts::new_run_id(&flow.name);
    let (run_dir, run_id) = crate::artifacts::reserve_run_dir(&state.runs_root, &wanted)
        .with_context(|| format!("reserving run dir for '{wanted}'"))?;
    let ownership = super::runs::lock_run_directory(&run_dir)?;
    let sessions_dir = run_dir.join("sessions");

    let tracked = TrackedRun::new(
        flow.clone(),
        run_plan.clone(),
        &extra_inputs,
        run_dir.clone(),
        sessions_dir,
    )
    .with_context(|| format!("initialising run '{run_id}'"))?
    .with_external_shutdown()
    .with_control(state.run_control());

    let tasks_meta: Vec<crate::state::TaskMeta> = flow
        .tasks
        .iter()
        .filter(|t| closure.as_ref().is_none_or(|set| set.contains(&t.id)))
        .map(|t| {
            (
                t.id.clone(),
                t.harness.clone(),
                t.model.clone(),
                t.optional,
                t.depends_on.clone(),
            )
        })
        .collect();
    let is_chat = flow_path.is_none();
    let flow_path = match flow_path {
        Some(_) if flow.tasks.iter().any(|task| task.husky.is_some()) => {
            let path = run_dir.join("flow.yml");
            tokio::fs::write(&path, crate::husky::snapshot_yaml(&flow)?)
                .await
                .context("saving the expanded flow")?;
            path
        }
        Some(path) => path,
        None => {
            let path = run_dir.join("chat.yml");
            tokio::fs::write(&path, flow_text)
                .await
                .context("saving the chat session")?;
            path
        }
    };
    let mut run_state = RunState::new(
        run_id.clone(),
        flow.name.clone(),
        flow_path,
        Some(run_dir.clone()),
        run_plan.levels.clone(),
        &tasks_meta,
    );
    for t in &flow.tasks {
        if let Some(n) = run_state.nodes.get_mut(&t.id) {
            n.permission_mode = t.permission_mode.or(flow.permission_mode);
            n.apply_task_relations(t);
        }
    }
    run_state.orchestration = flow.orchestration.clone();
    run_state.is_chat = is_chat;
    let emitter = Emitter::new(run_state);
    if is_chat {
        emitter.append_turn(
            "chat",
            crate::state::Role::Human,
            flow.inputs["message"].clone(),
        );
    }

    let epoch = tracked.epoch();
    // A supervisor can die as soon as the first child spawns. Leave a
    // recoverable snapshot even if the asynchronous writer never gets a turn.
    super::runs::write_state_snapshot(&run_dir.join("state.json"), &emitter.snapshot())
        .await
        .context("persisting the initial run state")?;

    // Persistence: every broadcast snapshot → state.json. Subscribe before
    // registration/execution so the writer cannot miss the first transition.
    let persister = spawn_persister(emitter.subscribe(), run_dir, ownership);

    // Register BEFORE spawning execution so a fast client can GET immediately.
    runs_guard(&state.runs).insert(
        run_id.clone(),
        ManagedRun {
            emitter: emitter.clone(),
            tracked: tracked.clone(),
            persister,
        },
    );
    // Close the boot/shutdown race: a boot already in flight when the signal
    // arrived may have missed the signal handler's registry snapshot. Such a
    // run is interrupted immediately; no late child may outlive the console.
    if state.shutdown.is_fired() {
        tracked.shutdown();
    }
    // Execution: each node launches as soon as its own inputs settle, under
    // the shared admission lock. No run-level lock is held here, so a manual
    // steer or rerun on a settled node is not serialized behind other branches;
    // the state-based claim guarantees one owner per node. Each worker settles
    // its own node, a panic included.
    state.spawn_driver(async move {
        tracked.run_all_at_epoch(&emitter, epoch).await;
    });

    Ok(run_id)
}

#[cfg(test)]
mod orchestration_error_tests {
    use super::*;

    #[test]
    fn conflict_status_is_carried_by_the_error_not_guessed_from_wording() {
        let conflict =
            crate::runner::OrchestrationError::conflicting("an active reviewer already exists");
        let plain = crate::runner::OrchestrationError::from(
            "node 'x' depends on a node that does not exist".to_string(),
        );
        assert_eq!(orchestration_error(conflict).0, StatusCode::CONFLICT);
        let plain = orchestration_error(plain);
        assert_eq!(plain.0, StatusCode::BAD_REQUEST);
        assert_eq!(plain.1, "node 'x' depends on a node that does not exist");
    }
}
