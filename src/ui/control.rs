use super::*;
use crate::runner::{rerunnable, NodeAction};

fn legacy_mutation_snapshot(m: &RunHandle) -> Result<RunState, ApiError> {
    m.emitter
        .try_snapshot()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))
}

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
    /// `restart` keeps the historical from-scratch rerun semantics (fresh
    /// workspace in worktree mode). `continue` starts the corrected agent in
    /// the same workspace and carries an explicit handoff brief with the
    /// previous output, diagnostics, transcript, and artifact pointers.
    #[serde(default)]
    pub(super) mode: RerunMode,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(super) enum RerunMode {
    #[default]
    Restart,
    Continue,
}

/// Operator edit for a node that has not started yet. The task is a full spec
/// (same shape as the canvas Brief), not a partial patch: topology is validated
/// unchanged and every leaf field is explicit, so applying it is atomic and
/// repeatable.
#[derive(Deserialize)]
pub(super) struct UpdateNodeReq {
    pub(super) node: String,
    pub(super) task: serde_json::Value,
}

/// Explicit consumer-side decision to run without dependencies that already
/// reached a terminal non-`Done` state.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UnblockReq {
    pub(super) node: String,
    pub(super) without: Vec<String>,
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
    validate_task_edit_mode(node, existing, incoming, flow, false)
}

/// True when `incoming` keeps a subset of the existing dependency list in its
/// original relative order. Reordering retained edges is not a narrowing: the
/// order is meaningful for patch application, so it remains immutable.
fn is_dependency_narrowing(existing: &[String], incoming: &[String]) -> bool {
    let mut rest = existing;
    for dep in incoming {
        let Some(pos) = rest.iter().position(|old| old == dep) else {
            return false;
        };
        rest = &rest[pos + 1..];
    }
    let mut seen = std::collections::HashSet::new();
    incoming.iter().all(|dep| seen.insert(dep))
}

fn validate_task_edit_mode(
    node: &str,
    existing: &Task,
    incoming: &Task,
    flow: &Flow,
    allow_dependency_narrowing: bool,
) -> Result<(), String> {
    if incoming.id != node {
        return Err(format!(
            "task id '{}' does not exactly match the edited node '{node}'",
            incoming.id
        ));
    }
    // Runtime provenance/review relations are graph facts, not leaf tuning.
    // They are established by spawn/verdict orchestration and changing them
    // through a config edit would rewrite history (or bypass review gates).
    for (field, before, after) in [
        ("spawned_by", &existing.spawned_by, &incoming.spawned_by),
        ("reviews", &existing.reviews, &incoming.reviews),
        ("continues", &existing.continues, &incoming.continues),
    ] {
        if before != after {
            return Err(format!(
                "task '{node}': changing {field} on a live run is not supported"
            ));
        }
    }
    // Empty `in` is allowed in Crew mode (role + chat messages suffice) and
    // when deps feed the prompt in Pipeline mode.
    if flow.mode == crate::config::FlowMode::Crew {
        let crew_errors = crate::config::validate_crew_task(incoming);
        if !crew_errors.is_empty() {
            return Err(crew_errors.join("; "));
        }
    } else if incoming.in_field.trim().is_empty() && incoming.depends_on.is_empty() {
        return Err(format!(
            "task '{node}': prompt (in) is empty (and no dependencies feed it)"
        ));
    }
    if let Err(error) = crate::config::validate_check(incoming) {
        return Err(error.to_string());
    }
    // Topology must not move. Keep the explicit edge list exactly as booted
    // (its order also determines dependency patch application); merely relying
    // on the union with ${steps…} would let a caller drop an explicit edge
    // while the prompt reference masked that drop. A prompt may start using a
    // dependency that already exists, but it may not introduce a reference to
    // a node outside the booted edge set — that is a new data dependency.
    let deps_narrowed = incoming.depends_on != existing.depends_on;
    if deps_narrowed
        && !(allow_dependency_narrowing
            && is_dependency_narrowing(&existing.depends_on, &incoming.depends_on))
    {
        return Err(format!(
            "task '{node}': changing dependencies on a live run is not supported — save it as a new flow instead"
        ));
    }
    for missing in &incoming.allow_missing {
        if !incoming.depends_on.iter().any(|dep| dep == missing) {
            return Err(format!(
                "task '{node}': allow_missing entry '{missing}' must also be in depends_on"
            ));
        }
    }
    let existing_refs: std::collections::BTreeSet<String> = step_refs(&existing.in_field)
        .into_iter()
        .chain(step_refs(existing.out.as_deref().unwrap_or("")))
        .collect();
    let incoming_refs = step_refs(&incoming.in_field)
        .into_iter()
        .chain(step_refs(incoming.out.as_deref().unwrap_or("")));
    for reference in incoming_refs {
        if deps_narrowed && !incoming.depends_on.iter().any(|dep| dep == &reference) {
            return Err(format!(
                "task '{node}': reference to '{reference}' remains after its dependency was removed"
            ));
        }
        if !existing_refs.contains(&reference)
            && !existing.depends_on.iter().any(|d| d == &reference)
        {
            return Err(format!(
                "task '{node}': introducing a reference to '{reference}' would change dependencies on a live run"
            ));
        }
    }
    // Resolve against the run's own harness table: a custom harness defined
    // in the flow is a legal fix (e.g. pointing a task at a working command),
    // and the model-support rule is the same one boot enforces.
    if let Some(error) = missing_task_harness(incoming) {
        return Err(error);
    }
    if incoming.failover.is_some() {
        let mut validation_flow = flow.clone();
        if let Some(slot) = validation_flow
            .tasks
            .iter_mut()
            .find(|task| task.id == incoming.id)
        {
            *slot = incoming.clone();
        } else {
            validation_flow.tasks.push(incoming.clone());
        }
        let errors = crate::runner::validate_failover_connectors(&validation_flow)
            .into_iter()
            .filter(|error| error.contains(&format!("task '{node}'")))
            .collect::<Vec<_>>();
        if !errors.is_empty() {
            return Err(errors.join("; "));
        }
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

/// Validate the runtime input references of a live task edit. `validate_task_edit`
/// is deliberately pure about topology/harnesses; this second gate uses the
/// run's resolved inputs (`inputs:` plus boot-time `--input` overrides), so a
/// pending edit cannot be committed merely to fail later with `unknown
/// reference` when the scheduler reaches it.
fn validate_task_input_refs(
    node: &str,
    task: &Task,
    inputs: &HashMap<String, String>,
) -> Result<(), String> {
    let mut missing = Vec::new();
    for text in [task.in_field.as_str(), task.out.as_deref().unwrap_or("")] {
        for key in input_refs(text) {
            if !inputs.contains_key(&key) && !missing.iter().any(|seen| seen == &key) {
                missing.push(key);
            }
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "task '{node}': {}: no value given",
        missing
            .iter()
            .map(|key| format!("${{inputs.{key}}}"))
            .collect::<Vec<_>>()
            .join(", ")
    ))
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
    let gate = m.emitter.persistence_snapshot();
    let status = gate.nodes.get(&req.node).map(|n| n.status);
    match status {
        Some(TaskStatus::Done) => {}
        // Stopped/failed nodes keep the session handle from their last attempt
        // (D12): steering resumes that session. A node stopped before it ever
        // ran has no session — the steer would die inside the worker AFTER the
        // claim flipped the node to Queued, so refuse here instead.
        Some(TaskStatus::Stopped | TaskStatus::Failed)
            if gate
                .nodes
                .get(&req.node)
                .is_some_and(|n| n.session.is_some()) => {}
        Some(TaskStatus::Waiting) => {
            let failover_parked = gate.pending_actions.iter().any(|action| {
                action.is_pending()
                    && matches!(
                        &action.payload,
                        crate::state::PendingActionKind::Failover { node, .. } if node == &req.node
                    )
            });
            let message = if failover_parked {
                format!(
                    "node '{}' is parked for a failover decision — approve or reject that action instead of steering",
                    req.node
                )
            } else {
                format!(
                    "node '{}' is waiting for an answer to its question — use POST /api/runs/:id/answer",
                    req.node
                )
            };
            return Err(ApiError(StatusCode::CONFLICT, message));
        }
        Some(other) => {
            return Err(ApiError(
                StatusCode::CONFLICT,
                format!("node '{}' is {}, not steerable", req.node, other.label()),
            ))
        }
        None => {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                format!("no node '{}'", req.node),
            ))
        }
    }
    if req.text.trim().is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "empty message".into()));
    }

    let context = planner_run_context(&state, req.attached_run.as_deref())?;
    // Strictly prove that the legacy ACK representation can be hydrated before
    // claiming. Once the claim is won there is no rollback path, so an
    // unrelated unreadable journal must fail admission here rather than leave
    // the node permanently queued. The post-claim ACK is generated only after
    // the driver has been spawned for the same reason.
    let _ack_preflight = legacy_mutation_snapshot(&m)?;
    let emitter = m.emitter.clone();
    let claim = m
        .tracked
        .claim_manual(&emitter, &req.node, NodeAction::Steer)
        .map_err(|e| ApiError(StatusCode::CONFLICT, e.to_string()))?;
    // Tracked as a driver so a console shutdown waits for it to settle. The
    // worker itself always releases the claim (panic included).
    let driver = RunHandle {
        emitter: m.emitter.clone(),
        tracked: m.tracked.clone(),
        crew: m.crew.clone(),
    };
    state.spawn_driver(async move {
        if let Err(e) = driver
            .tracked
            .steer_claimed(&emitter, claim, &req.text, req.graph, &context)
            .await
        {
            eprintln!("steer '{}' failed: {e:#}", req.node);
        }
    });
    let ack = legacy_mutation_snapshot(&m)?;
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
    Ok(Json(legacy_mutation_snapshot(&m)?))
}

pub(super) async fn rerun(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<RerunReq>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;

    // Parse and expand the canvas correction outside the admission lock (this
    // is pure syntax work). Everything that reads the live task, captures
    // handoff evidence, claims the node, or applies the override happens in
    // one admission critical section below: a concurrent /patch cannot change
    // topology between validation and use.
    let incoming: Option<crate::config::Task> = match &req.task {
        None => None,
        Some(tval) => {
            let mut incoming: crate::config::Task =
                serde_json::from_value(tval.clone()).map_err(|e| {
                    ApiError(StatusCode::BAD_REQUEST, format!("invalid task spec: {e}"))
                })?;
            crate::husky::expand_tasks(std::slice::from_mut(&mut incoming))
                .map_err(|errors| ApiError(StatusCode::BAD_REQUEST, errors.join("; ")))?;
            validate_task_input_refs(&req.node, &incoming, &m.tracked.inputs)
                .map_err(|msg| ApiError(StatusCode::BAD_REQUEST, msg))?;
            Some(incoming)
        }
    };
    let had_edit = incoming.is_some();

    let emitter = m.emitter.clone();
    // Hydration of the legacy ACK is an admission precondition, not a step
    // between claiming and spawning: there is no claim rollback if an
    // unrelated journal is unreadable. See the post-claim ordering below too.
    let _ack_preflight = legacy_mutation_snapshot(&m)?;
    let (claim, prior) = {
        let _admission = m.tracked.lock_graph();
        let prev = emitter
            .persistence_snapshot()
            .nodes
            .get(&req.node)
            .map(|n| n.status);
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

        if let Some(incoming) = &incoming {
            let existing = m.tracked.task(&req.node).ok_or_else(|| {
                ApiError(StatusCode::NOT_FOUND, format!("no node '{}'", req.node))
            })?;
            validate_task_edit(&req.node, &existing, incoming, &m.tracked.flow)
                .map_err(|msg| ApiError(StatusCode::BAD_REQUEST, msg))?;
            if req.mode == RerunMode::Continue
                && (incoming.cwd != existing.cwd || incoming.workspace != existing.workspace)
            {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    format!(
                        "task '{}': continue preserves the existing workspace; use restart to change cwd or workspace",
                        req.node
                    ),
                ));
            }
        }

        let claimed = if req.mode == RerunMode::Continue {
            m.tracked
                .claim_manual_continue_locked(&emitter, &req.node)
                .map(|(claim, prior)| (claim, Some(prior)))
                .map_err(|e| ApiError(StatusCode::CONFLICT, e.to_string()))?
        } else {
            (
                m.tracked
                    .claim_manual_locked(&emitter, &req.node, NodeAction::Rerun)
                    .map_err(|e| ApiError(StatusCode::CONFLICT, e.to_string()))?,
                None,
            )
        };

        // Claim won: apply the spec mutation in the same critical section.
        // The in-memory parts are infallible after validation; persistence is
        // best-effort and logged, never swallowed — the in-memory rerun must
        // not hinge on a disk write succeeding.
        if let Some(incoming) = incoming {
            m.tracked.override_task(incoming.clone());
            // Keep the observable meta honest (the Chat head shows harness·model).
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(&req.node) {
                    n.harness = incoming.harness.clone();
                    n.model = incoming.model.clone();
                    n.optional = incoming.optional;
                    n.permission_mode = incoming.permission_mode.or(m.tracked.flow.permission_mode);
                }
            });
        }
        claimed
    };

    // Persistence takes the same admission mutex internally. It must run only
    // after the override guard is dropped: the run-owned snapshot path
    // re-acquires that non-reentrant mutex.
    if had_edit {
        persist_task_edit_flow(&m, "rerun");
    }

    // Tracked as a driver so a console shutdown waits for it to settle. Spawn
    // before the strict ACK read: after a successful claim there is no safe
    // rollback, and a transient journal error must never strand the node in
    // Queued merely because the legacy response could not be materialized.
    let driver = RunHandle {
        emitter: m.emitter.clone(),
        tracked: m.tracked.clone(),
        crew: m.crew.clone(),
    };
    state.spawn_driver(async move {
        let result = match (req.mode, prior) {
            (RerunMode::Continue, Some(prior)) => {
                driver
                    .tracked
                    .continue_claimed(&emitter, claim, prior)
                    .await
            }
            _ => driver.tracked.rerun_claimed(&emitter, claim).await,
        };
        if let Err(e) = result {
            eprintln!("rerun '{}' failed: {e:#}", req.node);
        }
    });
    let ack = legacy_mutation_snapshot(&m)?;
    Ok(Json(ack))
}

/// Edit the configuration of a `pending` or `skipped` node after the pipeline
/// has already started. This deliberately shares rerun-with-fix validation: ids, topology
/// and provenance relations stay immutable, while prompt/output/model/harness,
/// cwd, timeout, env, args, permissions, watchdog knobs and utility flags may
/// be corrected before the scheduler resolves the node.
pub(super) async fn update_node(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<UpdateNodeReq>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    let mut incoming: crate::config::Task = serde_json::from_value(req.task.clone())
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("invalid task spec: {e}")))?;
    crate::husky::expand_tasks(std::slice::from_mut(&mut incoming))
        .map_err(|errors| ApiError(StatusCode::BAD_REQUEST, errors.join("; ")))?;
    validate_task_input_refs(&req.node, &incoming, &m.tracked.inputs)
        .map_err(|msg| ApiError(StatusCode::BAD_REQUEST, msg))?;
    let repaired_skipped = {
        // Read the current spec, validate immutable topology/provenance and
        // apply the pending-node override in one admission transaction. A
        // concurrent graph patch otherwise could change the dependency facts
        // between the check and the write. A skipped node never executed, so
        // it may additionally narrow its dependency list here; the corrected
        // brief and corrected edges commit in this same critical section.
        let _admission = m.tracked.lock_graph();
        let existing = m
            .tracked
            .task(&req.node)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no node '{}'", req.node)))?;
        let status = m
            .emitter
            .persistence_snapshot()
            .nodes
            .get(&req.node)
            .map(|node| node.status)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no node '{}'", req.node)))?;
        validate_task_edit_mode(
            &req.node,
            &existing,
            &incoming,
            &m.tracked.flow,
            status == crate::state::TaskStatus::Skipped,
        )
        .map_err(|msg| ApiError(StatusCode::BAD_REQUEST, msg))?;
        m.tracked
            .update_pending_task_locked(&m.emitter, incoming, m.tracked.flow.permission_mode)
            .map_err(|e| ApiError(StatusCode::CONFLICT, e))?;
        status == crate::state::TaskStatus::Skipped
    };
    persist_task_edit_flow(&m, "update-node");
    if repaired_skipped {
        let tracked = m.tracked.clone();
        let emitter = m.emitter.clone();
        let node = req.node.clone();
        let epoch = m.tracked.epoch();
        state.spawn_driver(async move { tracked.launch_at_epoch(&emitter, &node, epoch).await });
    }
    Ok(Json(legacy_mutation_snapshot(&m)?))
}

/// Run a pending/skipped consumer without terminal non-`Done` dependencies.
/// The effective task is persisted to `<run>/flow.yml`, so a restart keeps the
/// same consumer-side missing-output contract.
pub(super) async fn unblock_node(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Json(req): Json<UnblockReq>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    {
        let _admission = m.tracked.lock_graph();
        let repaired = m
            .tracked
            .validated_unblock_task_locked(&m.emitter, &req.node, &req.without)
            .map_err(|error| {
                let status = match error.kind {
                    crate::runner::UnblockErrorKind::NodeNotFound
                    | crate::runner::UnblockErrorKind::DependencyNotFound => StatusCode::NOT_FOUND,
                    crate::runner::UnblockErrorKind::InvalidWithout
                    | crate::runner::UnblockErrorKind::NotADependency => StatusCode::BAD_REQUEST,
                    crate::runner::UnblockErrorKind::NodeNotRepairable
                    | crate::runner::UnblockErrorKind::DependencyNotFailed => StatusCode::CONFLICT,
                };
                ApiError(status, error.to_string())
            })?;
        let mut flow = m.tracked.effective_flow();
        let Some(slot) = flow.tasks.iter_mut().find(|task| task.id == repaired.id) else {
            return Err(ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("node '{}' is missing from the effective flow", req.node),
            ));
        };
        *slot = repaired.clone();
        write_run_flow_locked(&m, &flow)?;
        m.tracked.apply_unblock_task_locked(&m.emitter, repaired);
    }
    let tracked = m.tracked.clone();
    let emitter = m.emitter.clone();
    let node = req.node.clone();
    let epoch = m.tracked.epoch();
    state.spawn_driver(async move { tracked.launch_at_epoch(&emitter, &node, epoch).await });
    Ok(Json(legacy_mutation_snapshot(&m)?))
}

pub(super) async fn rerun_stale(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    let epoch = m.tracked.epoch();
    let ack = legacy_mutation_snapshot(&m)?;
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
pub(super) struct SingleSpawnReq {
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
    after: Option<Vec<String>>,
    #[serde(default)]
    reviews: Option<String>,
    #[serde(default)]
    skills: Vec<String>,
    #[serde(default)]
    permission_mode: Option<crate::config::PermissionMode>,
    #[serde(default)]
    reason: Option<String>,
}

/// Agent-authored fields only. Trusted Fleet presets are expanded after decoding.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BatchTaskReq {
    id: String,
    #[serde(rename = "in")]
    task_text: String,
    husky: Option<String>,
    harness: Option<String>,
    model: Option<String>,
    out: Option<String>,
    #[serde(default)]
    depends_on: Vec<String>,
    reviews: Option<String>,
    #[serde(default)]
    optional: bool,
    permission_mode: Option<crate::config::PermissionMode>,
    #[serde(default)]
    skills: Vec<String>,
    team_context: Option<bool>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum SpawnReq {
    Batch {
        tasks: Vec<BatchTaskReq>,
        reason: Option<String>,
    },
    Single(SingleSpawnReq),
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
    pub(super) resolution: Option<String>,
    #[serde(default)]
    pub(super) note: Option<String>,
    #[serde(default)]
    pub(super) reason: Option<String>,
    #[serde(default)]
    pub(super) candidate: Option<crate::config::FailoverTarget>,
}

const MAX_MESSAGE_BODY_BYTES: usize = 16_384;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SendMessageReq {
    to: String,
    body: String,
    #[serde(default)]
    from: Option<String>,
}

#[derive(Deserialize, Default)]
pub(super) struct MessagesQuery {
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    unread: Option<bool>,
    #[serde(default)]
    all: Option<bool>,
    #[serde(default)]
    mark_read: Option<bool>,
}

fn caller_agent(extensions: &axum::http::Extensions) -> Option<&crate::control::AgentClaims> {
    match extensions.get::<super::auth::CallerIdentity>() {
        Some(super::auth::CallerIdentity::Agent(claims)) => Some(claims),
        _ => None,
    }
}

fn orchestration_error(error: crate::runner::OrchestrationError) -> ApiError {
    use crate::runner::OrchestrationError;
    let status = match error {
        OrchestrationError::Conflict(_) => StatusCode::CONFLICT,
        OrchestrationError::Forbidden(_) => StatusCode::FORBIDDEN,
        OrchestrationError::Invalid(_) => StatusCode::BAD_REQUEST,
        OrchestrationError::Persistence(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError(status, error.to_string())
}

fn generated_spawn_id(m: &RunHandle, req: &SingleSpawnReq) -> String {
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
    let mut existing: std::collections::HashSet<String> =
        m.tracked.tasks().into_iter().map(|t| t.id).collect();
    for action in m
        .emitter
        .persistence_snapshot()
        .pending_actions
        .iter()
        .filter(|a| a.is_pending())
    {
        existing.extend(action.proposed_tasks().iter().map(|t| t.id.clone()));
    }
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

impl BatchTaskReq {
    fn into_task(self) -> Task {
        Task {
            id: self.id,
            role: None,
            read_only: false,
            harness: self.harness.unwrap_or_default(),
            husky: self.husky,
            model: self.model,
            in_field: self.task_text,
            out: self.out,
            depends_on: self.depends_on,
            allow_missing: Vec::new(),
            failover: None,
            reviews: self.reviews,
            optional: self.optional,
            permission_mode: self.permission_mode,
            skills: self.skills,
            team_context: self.team_context,
            spawned_by: None,
            continues: None,
            view: None,
            cwd: None,
            workspace: None,
            check: None,
            condition: None,
            arm: None,
            runs: vec![],
            run_conditions: Default::default(),
            check_repeats: None,
            timeout_secs: None,
            args: Vec::new(),
            env: Default::default(),
            pos: None,
            chat: None,
            watchdog: None,
        }
    }
}

impl SingleSpawnReq {
    fn into_task(self, m: &RunHandle, caller: Option<&str>) -> Result<Task, ApiError> {
        let id = generated_spawn_id(m, &self);
        // The single-task wire shape stays the same: omission is the legacy
        // default, while an explicit empty list is the CLI's --independent.
        let mut after = self
            .after
            .unwrap_or_else(|| caller.into_iter().map(str::to_owned).collect());
        // Single spawn historically accepts reviews without a matching --after.
        if let Some(target) = &self.reviews {
            after.push(target.clone());
        }
        Ok(BatchTaskReq {
            id,
            task_text: self.task_text,
            harness: self.harness,
            husky: self.husky,
            model: self.model,
            out: self.out,
            depends_on: after,
            reviews: self.reviews,
            optional: false,
            permission_mode: self.permission_mode,
            skills: self.skills,
            team_context: None,
        }
        .into_task())
    }
}

/// Launch each newly committed and persisted node through the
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
    for node in added {
        let (tracked, emitter) = (m.tracked.clone(), m.emitter.clone());
        state.spawn_driver(async move { tracked.launch_at_epoch(&emitter, &node, epoch).await });
    }
}

/// Cancel every unresolved orchestration action when a run is stopped or the
/// console shuts down. The action log remains visible as provenance, but no
/// approval can resurrect work after the owning run was interrupted.
pub(super) fn cancel_pending_actions(emitter: &Emitter, resolution: &str) {
    emitter.mutate_control_if_changed(|st| {
        crate::state::settle_pending_actions(
            st,
            crate::state::PendingActionStatus::Cancelled,
            resolution,
        ) > 0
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
            if let Some(coord) = &m.crew {
                let active_chains: Vec<String> = m.emitter.read(|st| {
                    st.crew
                        .as_ref()
                        .map(|c| {
                            c.chains
                                .values()
                                .filter(|ch| ch.status == crate::crew::model::ChainStatus::Active)
                                .map(|ch| ch.id.clone())
                                .collect()
                        })
                        .unwrap_or_default()
                });
                for cid in active_chains {
                    let _ = coord.stop_chain(&cid);
                }
            } else {
                let _admission = m.tracked.lock_graph();
                m.tracked.stop_run();
                cancel_pending_actions(&m.emitter, "run stopped");
            }
        }
        Some(node) => {
            let status = m
                .emitter
                .persistence_snapshot()
                .nodes
                .get(&node)
                .map(|n| n.status);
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
    Ok(Json(legacy_mutation_snapshot(&m)?))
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
    let kind = m.emitter.persistence_snapshot().kind;
    if kind == crate::state::RunKind::Chat {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "a planner chat has no editable graph".into(),
        ));
    }
    if kind == crate::state::RunKind::Crew && (!patch.wire.is_empty() || !patch.unwire.is_empty()) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "crew mode has no DAG edges".into(),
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
    if kind == crate::state::RunKind::Crew {
        if let Some(coord) = &m.crew {
            coord.wake();
        }
    } else {
        launch_added_nodes(&state, &m, epoch, added);
    }
    Ok(Json(legacy_mutation_snapshot(&m)?))
}

/// Narrow dynamic-graph mutation available to scoped agents: propose or
/// commit one task or an atomic subgraph. Unlike raw `/patch`, this request carries no
/// argv/env/cwd/workspace escape hatches and every guardrail is re-checked in
/// the runner's admission critical section.
pub(super) async fn spawn_node(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: axum::http::Extensions,
    Json(req): Json<SpawnReq>,
) -> Result<axum::response::Response, ApiError> {
    let m = lookup(&state, &id)?;
    let snap = m.emitter.persistence_snapshot();
    if snap.is_chat || snap.kind == crate::state::RunKind::Crew {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            if snap.kind == crate::state::RunKind::Crew {
                "crew mode does not support DAG spawn".into()
            } else {
                "a planner chat has no orchestration graph".into()
            },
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
    let epoch = m.tracked.epoch();
    let is_batch = matches!(req, SpawnReq::Batch { .. });
    let outcome = match req {
        SpawnReq::Single(mut req) => {
            let reason = req.reason.take();
            let task = req.into_task(&m, caller.node_id())?;
            m.tracked
                .orchestrated_spawn(&m.emitter, caller, task, reason)
        }
        SpawnReq::Batch { tasks, reason } => {
            let tasks = tasks.into_iter().map(BatchTaskReq::into_task).collect();
            m.tracked
                .orchestrated_spawn_batch(&m.emitter, caller, tasks, reason)
        }
    }
    .map_err(orchestration_error)?;
    let mut body = json!({
        "run_id": id,
        "depth": outcome.depth,
        "held_downstream": outcome.held_downstream,
    });
    if is_batch {
        body["node_ids"] = json!(outcome.node_ids);
    } else {
        body["node_id"] = json!(outcome.node_ids[0]);
    }
    let status = if let Some(action) = outcome.action {
        body["status"] = json!("pending_approval");
        body["action_id"] = json!(action.id);
        body["action"] = json!(action);
        StatusCode::ACCEPTED
    } else {
        launch_added_nodes(&state, &m, epoch, outcome.added);
        body["status"] = json!("spawned");
        body["state"] = json!(legacy_mutation_snapshot(&m)?);
        StatusCode::CREATED
    };
    Ok((status, Json(body)).into_response())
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
    if m.emitter.persistence_snapshot().kind == crate::state::RunKind::Crew {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "crew mode does not support DAG verdict".into(),
        ));
    }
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
        persist_run_flow(&m);
        launch_added_nodes(&state, &m, epoch, outcome.added.clone());
    }
    let state_now = legacy_mutation_snapshot(&m)?;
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

pub(super) async fn send_message(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: axum::http::Extensions,
    Json(req): Json<SendMessageReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let snap = m.emitter.persistence_snapshot();
    if snap.is_chat {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "messages are not supported in planner chats".into(),
        ));
    }
    let to = req.to.trim();
    if to.is_empty() || !snap.nodes.contains_key(to) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("unknown target node '{to}'"),
        ));
    }
    if req.body.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "message body cannot be empty".into(),
        ));
    }
    if req.body.len() > MAX_MESSAGE_BODY_BYTES {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("message body exceeds {MAX_MESSAGE_BODY_BYTES} bytes"),
        ));
    }
    let from = if let Some(claims) = caller_agent(&extensions) {
        claims.node_id.clone()
    } else {
        req.from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("operator")
            .to_string()
    };
    let to = to.to_string();
    let body = req.body;
    let created_at = epoch_secs();
    let message = m.emitter.mutate_control(|st| {
        let mut next = st.messages.len() + 1;
        let msg_id = loop {
            let candidate = format!("msg-{next}");
            if !st.messages.iter().any(|existing| existing.id == candidate) {
                break candidate;
            }
            next += 1;
        };
        let msg = crate::state::AgentMessage {
            id: msg_id,
            from,
            to,
            body,
            created_at,
            read_at: None,
        };
        st.messages.push(msg.clone());
        msg
    });
    Ok(Json(json!({ "message": message })))
}

pub(super) async fn list_messages(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    Query(query): Query<MessagesQuery>,
    extensions: axum::http::Extensions,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let agent = caller_agent(&extensions);
    let explicit_to = query
        .to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effective_to = if query.all == Some(true) {
        explicit_to
    } else if let Some(to) = explicit_to {
        Some(to)
    } else {
        agent.map(|c| c.node_id.clone())
    };
    let only_unread = query.unread == Some(true);
    let mark_read = query.mark_read == Some(true);

    let initial_snap = m.emitter.persistence_snapshot();
    let needs_mark = mark_read
        && initial_snap.messages.iter().any(|msg| {
            msg.read_at.is_none()
                && effective_to.as_deref().is_none_or(|t| msg.to == t)
                && agent.is_none_or(|c| msg.to == c.node_id)
        });

    let messages: Vec<crate::state::AgentMessage> = if needs_mark {
        let now = epoch_secs();
        m.emitter.mutate_control(|st| {
            let mut out = Vec::new();
            for msg in &mut st.messages {
                let matches_filter = effective_to.as_deref().is_none_or(|t| msg.to == t)
                    && (!only_unread || msg.read_at.is_none());
                if matches_filter {
                    if msg.read_at.is_none() && agent.is_none_or(|c| msg.to == c.node_id) {
                        msg.read_at = Some(now);
                    }
                    out.push(msg.clone());
                }
            }
            out
        })
    } else {
        initial_snap
            .messages
            .into_iter()
            .filter(|msg| {
                effective_to.as_deref().is_none_or(|t| msg.to == t)
                    && (!only_unread || msg.read_at.is_none())
            })
            .collect()
    };

    Ok(Json(json!({ "messages": messages })))
}

pub(super) async fn list_actions(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<Json<Vec<crate::state::PendingAction>>, ApiError> {
    let m = lookup(&state, &id)?;
    Ok(Json(m.emitter.persistence_snapshot().pending_actions))
}

pub(super) async fn approve_action(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, action_id)): AxPath<(String, String)>,
    Json(req): Json<ActionDecisionReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let is_failover = m
        .emitter
        .persistence_snapshot()
        .pending_actions
        .iter()
        .find(|action| action.id == action_id)
        .is_some_and(|action| {
            matches!(
                action.payload,
                crate::state::PendingActionKind::Failover { .. }
            )
        });
    if is_failover {
        let launch = m
            .tracked
            .approve_failover_action(
                &m.emitter,
                &action_id,
                req.resolution.as_deref(),
                req.candidate,
            )
            .map_err(orchestration_error)?;
        let node = match &launch.action.payload {
            crate::state::PendingActionKind::Failover { node, .. } => node.clone(),
            _ => unreachable!("validated failover action"),
        };
        let tracked = m.tracked.clone();
        let emitter = m.emitter.clone();
        let log_node = node.clone();
        state.spawn_driver(async move {
            if let Err(error) = tracked
                .continue_claimed(&emitter, launch.claim, launch.prior)
                .await
            {
                eprintln!("warning: failover continuation for '{log_node}' ended early: {error:#}");
            }
        });
        let snap = legacy_mutation_snapshot(&m)?;
        let action = snap
            .pending_actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
            .unwrap_or(launch.action);
        return Ok(Json(json!({
            "status": "approved",
            "action": action,
            "node": node,
            "state": snap,
        })));
    }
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
    if !outcome.added.is_empty()
        && matches!(
            outcome.action.payload,
            crate::state::PendingActionKind::FeedbackIteration { .. }
                | crate::state::PendingActionKind::ReviewEscalation { .. }
        )
    {
        persist_run_flow(&m);
    }
    let node_ids = matches!(
        outcome.action.payload,
        crate::state::PendingActionKind::SpawnBatch { .. }
    )
    .then(|| outcome.added.clone());
    launch_added_nodes(&state, &m, epoch, outcome.added);
    let snap = legacy_mutation_snapshot(&m)?;
    let action = snap
        .pending_actions
        .iter()
        .find(|a| a.id == action_id)
        .cloned()
        .unwrap_or(outcome.action);
    let mut body = json!({"status": "approved", "action": action, "state": snap});
    if let Some(ids) = node_ids {
        body["node_ids"] = json!(ids);
    }
    Ok(Json(body))
}

pub(super) async fn reject_action(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, action_id)): AxPath<(String, String)>,
    Json(req): Json<ActionDecisionReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let is_failover = m
        .emitter
        .persistence_snapshot()
        .pending_actions
        .iter()
        .find(|action| action.id == action_id)
        .is_some_and(|action| {
            matches!(
                action.payload,
                crate::state::PendingActionKind::Failover { .. }
            )
        });
    let original_action = if is_failover {
        m.tracked
            .reject_failover_action(
                &m.emitter,
                &action_id,
                req.reason.as_deref().or(req.note.as_deref()),
            )
            .map_err(orchestration_error)?
    } else {
        m.tracked
            .reject_action(
                &m.emitter,
                &action_id,
                req.reason.as_deref().or(req.note.as_deref()),
            )
            .map_err(orchestration_error)?
            .action
    };
    let snap = legacy_mutation_snapshot(&m)?;
    let action = snap
        .pending_actions
        .iter()
        .find(|a| a.id == action_id)
        .cloned()
        .unwrap_or(original_action);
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
    // Team context consumes graph/status/message metadata and task specs, not
    // journal payloads; keep it on the compact projection.
    let snap = m.emitter.persistence_snapshot();
    let flow = crate::team::with_runtime_inputs(&m.tracked.effective_flow(), &m.tracked.inputs);
    crate::team::build_team_context(&snap, &flow, &node, None)
        .map(Json)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")))
}

fn run_flow_yaml(flow: &Flow) -> Result<String, ApiError> {
    crate::husky::snapshot_yaml(flow).map_err(|e| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("serialising flow: {e}"),
        )
    })
}

/// Persist a live leaf-task correction without ever rewriting user/repo or
/// saved-builder YAML. Every run gets its own effective-graph snapshot at
/// `<run>/flow.yml`; two runs booted from the same source file must recover
/// their independent edits, not overwrite each other's shared boot file.
pub(super) fn persist_task_edit_flow(m: &RunHandle, operation: &str) {
    // Serialize the read-modify-write of the effective flow with task/graph
    // admissions. Two concurrent node edits can otherwise persist in the wrong
    // order: the loser may write a snapshot that does not yet contain the
    // winner's override, so a restart silently reverts one correction.
    let _admission = m.tracked.lock_graph();
    if m.emitter.persistence_snapshot().out_dir.is_some() {
        persist_run_flow_locked(m);
    } else {
        eprintln!(
            "warning: {operation} could not persist the flow fix: run has no artifact directory"
        );
    }
}

fn persist_run_flow(m: &RunHandle) {
    let _admission = m.tracked.lock_graph();
    persist_run_flow_locked(m);
}

/// Persist `<run>/flow.yml`. Caller must hold the admission lock, which makes
/// the effective-flow snapshot and the atomic file write one serialization
/// point with graph/task mutations.
fn write_run_flow_locked(m: &RunHandle, flow: &Flow) -> Result<(), ApiError> {
    let Some(dir) = m.emitter.persistence_snapshot().out_dir else {
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "run has no artifact directory".into(),
        ));
    };
    let path = dir.join("flow.yml");
    let yaml = run_flow_yaml(flow)?;
    crate::artifacts::write_atomic(&path, yaml.as_bytes()).map_err(|e| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("writing {}: {e}", path.display()),
        )
    })?;
    m.emitter.mutate_control(|st| st.flow_path = path.clone());
    Ok(())
}

fn persist_run_flow_locked(m: &RunHandle) {
    if m.emitter.persistence_snapshot().out_dir.is_none() {
        return;
    }
    let flow = m.tracked.effective_flow();
    if let Err(e) = write_run_flow_locked(m, &flow) {
        eprintln!("warning: could not persist the edited graph: {}", e.1);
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
    if flow.mode == crate::config::FlowMode::Crew {
        return super::crew::boot_crew_flow(state, flow, extra_inputs, flow_path).await;
    }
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
    let template_origin = flow_path
        .as_deref()
        .map(|p| crate::state::RunOrigin::template(&state.flows_root, p));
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
    run_state.origin = template_origin;
    run_state.kind = if is_chat {
        crate::state::RunKind::Chat
    } else {
        crate::state::RunKind::Pipeline
    };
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
    super::runs::write_state_snapshot(&run_dir.join("state.json"), &emitter.persistence_snapshot())
        .await
        .context("persisting the initial run state")?;

    // Persistence: published revisions → state.json. Subscribe before
    // registration/execution so the writer cannot miss the first transition.
    let persister = spawn_persister(emitter.clone(), run_dir, ownership);

    // Register BEFORE spawning execution so a fast client can GET immediately.
    runs_guard(&state.runs).insert(
        run_id.clone(),
        ManagedRun {
            emitter: emitter.clone(),
            tracked: tracked.clone(),
            persister,
            crew: None,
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

#[cfg(test)]
mod task_edit_validation_tests {
    use super::*;

    fn task(yaml: &str) -> crate::config::Task {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn flow() -> Flow {
        serde_yaml::from_str("name: validation\ntasks: []\n").unwrap()
    }

    #[test]
    fn edit_cannot_mask_an_explicit_edge_drop_with_a_step_reference() {
        let existing = task("id: a\nharness: echo\nin: use ${steps.b.output}\ndepends_on: [b]\n");
        let mut incoming = existing.clone();
        incoming.depends_on.clear();
        let err = validate_task_edit("a", &existing, &incoming, &flow()).unwrap_err();
        assert!(err.contains("changing dependencies"), "{err}");
    }

    #[test]
    fn edit_may_use_an_existing_edge_but_not_introduce_a_new_step_edge() {
        let existing = task("id: a\nharness: echo\nin: hi\ndepends_on: [b]\n");
        let mut use_existing = existing.clone();
        use_existing.in_field = "read ${steps.b.dir}".into();
        validate_task_edit("a", &existing, &use_existing, &flow()).unwrap();

        let mut use_new = existing.clone();
        use_new.in_field = "read ${steps.c.dir}".into();
        let err = validate_task_edit("a", &existing, &use_new, &flow()).unwrap_err();
        assert!(err.contains("introducing a reference to 'c'"), "{err}");
    }
}

#[cfg(test)]
mod cancel_pending_actions_tests {
    use super::*;

    fn pending_action() -> crate::state::PendingAction {
        crate::state::PendingAction {
            id: "act-1".into(),
            status: crate::state::PendingActionStatus::Pending,
            requested_by: "a".into(),
            reason: None,
            created_at: 10,
            resolved_at: None,
            resolution: None,
            payload: crate::state::PendingActionKind::Spawn {
                task: Box::new(
                    serde_yaml::from_str("id: helper\nharness: echo\nin: help\n").unwrap(),
                ),
                depth: 1,
                review_round: 0,
                held_downstream: vec![],
            },
        }
    }

    fn emitter() -> Emitter {
        let mut st = RunState::new(
            "cancel-noop".into(),
            "cancel-noop".into(),
            "flow.yml".into(),
            None,
            vec![vec!["a".into()]],
            &[("a".into(), "echo".into(), None, false, vec![])],
        );
        st.created_at = 10;
        st.updated_at = 100;
        st.activity_at = Some(100);
        Emitter::new(st)
    }

    #[test]
    fn no_op_cancellation_publishes_no_revision_and_keeps_timestamps() {
        let emitter = emitter();
        let mut rx = emitter.subscribe();
        cancel_pending_actions(&emitter, "run stopped");
        let snap = emitter.persistence_snapshot();
        assert_eq!(snap.updated_at, 100);
        assert_eq!(snap.activity_at, Some(100));
        assert_eq!(snap.rev, 0);
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    }

    #[test]
    fn pending_cancellation_still_publishes_a_real_revision() {
        let emitter = emitter();
        emitter.mutate_control(|st| st.pending_actions.push(pending_action()));
        let before = emitter.persistence_snapshot().rev;
        cancel_pending_actions(&emitter, "run stopped");
        let snap = emitter.persistence_snapshot();
        assert_eq!(snap.rev, before + 1);
        assert_eq!(
            snap.pending_actions[0].status,
            crate::state::PendingActionStatus::Cancelled
        );
        assert_eq!(
            snap.pending_actions[0].resolution.as_deref(),
            Some("run stopped")
        );
        assert!(snap.pending_actions[0].resolved_at.is_some());
    }
}
