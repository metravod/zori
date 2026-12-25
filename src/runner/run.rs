use super::*;
use futures_util::FutureExt;

/// A live run the console can inspect, steer and re-execute. Owns everything
/// static about a run (flow, plan, resolved inputs, directories); the mutable
/// status/transcript lives in the [`Emitter`] passed to each method.
#[derive(Clone)]
pub struct TrackedRun {
    pub flow: Flow,
    pub plan: ExecutionPlan,
    pub inputs: HashMap<String, String>,
    pub default_timeout: u64,
    /// Isolated coddy sessions root (one dir per run → `-sessions-dir`).
    pub sessions_dir: PathBuf,
    /// Where artifacts + `state.json` go.
    pub out_dir: PathBuf,
    /// The run's artifact tree + manifest (attempts under `tasks/<id>/`).
    pub art: RunArtifacts,
    /// Serializes the short graph/admission transaction, never a worker.
    pub(super) admission: Arc<StdMutex<()>>,
    stops_changed: Arc<tokio::sync::Notify>,
    permits: Arc<Semaphore>,
    /// Operator edits applied to individual tasks after boot (the console's
    /// rerun-with-fix): topology stays frozen — an edit may correct leaf
    /// fields (model, prompt, out, cwd, timeout, args, env, optional) but not
    /// ids or edges. Every driver sees the same corrections.
    pub(super) overrides: Arc<std::sync::RwLock<HashMap<String, Task>>>,
    /// Operator-migrated Crew workspace mode. Kept separate from the boot flow
    /// so `effective_flow()` and every later flow.yml persistence preserve the
    /// migration even though the original flow spec remains immutable.
    pub(super) crew_workspace_override:
        Arc<std::sync::RwLock<Option<crate::config::CrewWorkspaceMode>>>,
    /// Wakes waiters after an addressed answer is committed to the snapshot.
    answers: Arc<tokio::sync::Notify>,
    operator_input_closed: Arc<AtomicBool>,
    unattended: bool,
    /// The live canvas graph the operator last sent with a chat turn (steer or
    /// an ASK answer). The planner's next prompt is built on THIS, not on the
    /// stale graph still in its session, so a node the operator dragged or a
    /// model they switched while the agent was thinking is not rolled back on
    /// the next proposal. Behind an `Arc` so the driver clones and the exec
    /// loop (which builds the ASK-answer resume after `answer_question` has
    /// returned) all see the same latest board. `None` until a turn carries
    /// one; only the chat planner populates it.
    pub(super) canvas: Arc<StdMutex<Option<serde_json::Value>>>,
    /// Live graph edits since boot (nodes added or removed by the operator).
    pub(super) topology: Arc<std::sync::RwLock<super::graph::Topology>>,
    /// The operator's run-level stop (D12), as a monotonically increasing
    /// epoch: each `stop_run` bumps it and fires every live node flag, so
    /// in-flight attempts die via their [`StopSet`] and every admission
    /// taken under an older epoch is denied. A new drive (a rerun, a steer,
    /// a refresh) captures the *current* epoch — a stale stop can never
    /// reach into it.
    stop_epoch: Arc<AtomicU64>,
    /// Supervisor shutdown is deliberately separate from the operator's stop:
    /// both interrupt attempts through the same flags, but only the latter is
    /// reported as "stopped by operator". Once set, no admission may spawn a
    /// fresh child even if its captured epoch happens to match.
    shutdown: StopFlag,
    /// Keep the legacy process-exiting handler for embedded callers that
    /// have not opted into owning shutdown. Both frontends manage it explicitly.
    pub(super) death_handlers: bool,
    /// Per-node stop flags, created on demand by `stop_node` so a click on a
    /// `Pending` node is honoured when the scheduler reaches it. Each fresh
    /// admission checks its flag (see [`Self::admit`]). The driver clears the
    /// flag before it releases ownership.
    stop_nodes: Arc<StdMutex<HashMap<String, StopFlag>>>,
    /// Optional live control-plane wiring (attached when hosted by `zori ui`)
    /// for issuing ephemeral per-node scoped tokens (`ZORI_ENDPOINT`/`ZORI_TOKEN`).
    pub(super) control: Option<crate::control::RunControl>,
    /// Test-only probe fired once an attempt is fully prepared, immediately
    /// before the OS spawn — the one admission window the public stop APIs
    /// cannot reach from outside.
    #[cfg(test)]
    pub(super) pre_spawn_probe: Option<PreSpawnProbe>,
}

/// A probe that runs in `exec_once` right before `spawn_captured`.
#[cfg(test)]
pub(super) type PreSpawnProbe = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NodeAction {
    Steer,
    Rerun,
    Failover,
}

pub(crate) struct NodeClaim {
    id: String,
    epoch: u64,
}

/// Immutable evidence captured BEFORE a continuation reconfigures/resets the
/// visible node. A cross-harness/model continuation cannot resume the old CLI
/// process session truthfully, so the runner packages this evidence into the
/// fresh session's brief instead of silently discarding it.
#[derive(Clone)]
pub(crate) struct NodeHandoff {
    pub status: TaskStatus,
    pub harness: String,
    pub model: Option<String>,
    pub output: String,
    pub stderr: String,
    pub session: Option<SessionRef>,
    pub turns: Vec<crate::state::Turn>,
    pub failure: Option<crate::watchdog::FailureInfo>,
}

impl NodeHandoff {
    pub(crate) fn capture(emitter: &Emitter, id: &str) -> Result<Option<Self>> {
        let snap = emitter.try_snapshot_hydrating([id])?;
        let Some(node) = snap.nodes.get(id) else {
            return Ok(None);
        };
        Ok(Some(Self {
            status: node.status,
            harness: node.harness.clone(),
            model: node.model.clone(),
            output: node.output.clone(),
            stderr: node.stderr.clone(),
            session: node.session.clone(),
            turns: node.turns.clone(),
            failure: node
                .metrics
                .as_ref()
                .and_then(|metrics| metrics.last_failure.clone()),
        }))
    }
}

fn pair_label(harness: &str, model: Option<&str>) -> String {
    match model.filter(|m| !m.trim().is_empty()) {
        Some(model) => format!("{harness}/{model}"),
        None => format!("{harness}/default"),
    }
}

fn tail_text(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let tail: String = text.chars().skip(total.saturating_sub(max_chars)).collect();
    format!(
        "[… {} earlier characters omitted …]\n{tail}",
        total - max_chars
    )
}

pub(crate) fn rerunnable(status: TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Done
            | TaskStatus::Stale
            | TaskStatus::Failed
            | TaskStatus::Skipped
            | TaskStatus::Stopped
    )
}

fn blocker_names_with_missing<'a>(
    state: &crate::state::RunState,
    deps: &'a [String],
    allow_missing: &[String],
) -> Vec<&'a str> {
    deps.iter()
        .filter(|id| {
            !allow_missing.iter().any(|missing| missing == *id)
                && !state.nodes.get(*id).is_some_and(|p| {
                    p.status == TaskStatus::Done || (p.optional && p.status.is_terminal())
                })
        })
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
fn blocker_names<'a>(state: &crate::state::RunState, deps: &'a [String]) -> Vec<&'a str> {
    blocker_names_with_missing(state, deps, &[])
}

/// Collect the transitive upstream `Done` ancestors of `task` in topological
/// post-order (preserving each node's declared `depends_on` order and emitting
/// every ancestor at most once), so diamond DAGs apply each ancestor's
/// incremental `delta.patch` exactly once without conflicts.
pub(super) fn collect_patch_deps(
    snap: &crate::state::RunState,
    task: &Task,
    allow_missing_by_node: &HashMap<String, Vec<String>>,
) -> Vec<(String, bool)> {
    fn visit(
        snap: &crate::state::RunState,
        id: &str,
        allow_missing_by_node: &HashMap<String, Vec<String>>,
        visited: &mut std::collections::HashSet<String>,
        out: &mut Vec<(String, bool)>,
    ) {
        if !visited.insert(id.to_string()) {
            return;
        }
        let Some(node) = snap.nodes.get(id) else {
            return;
        };
        if node.status != TaskStatus::Done {
            return;
        }
        for parent in &node.depends_on {
            let missing = allow_missing_by_node
                .get(id)
                .is_some_and(|missing| missing.iter().any(|m| m == parent));
            if !missing {
                visit(snap, parent, allow_missing_by_node, visited, out);
            }
        }
        out.push((id.to_string(), node.optional));
    }
    let mut visited = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dep in &task.depends_on {
        if task.allow_missing.iter().any(|missing| missing == dep) {
            continue;
        }
        visit(snap, dep, allow_missing_by_node, &mut visited, &mut out);
    }
    out
}

pub(super) fn upstream_ids<'a>(
    state: &'a crate::state::RunState,
    id: &str,
) -> std::collections::HashSet<&'a str> {
    let mut frontier = vec![id];
    let mut seen = std::collections::HashSet::new();
    while let Some(cur) = frontier.pop() {
        if let Some(node) = state.nodes.get(cur) {
            for dep in &node.depends_on {
                if seen.insert(dep.as_str()) {
                    frontier.push(dep);
                }
            }
        }
    }
    seen
}

fn downstream_ids(state: &crate::state::RunState, id: &str) -> Vec<String> {
    let mut frontier = vec![id];
    let mut seen = std::collections::HashSet::new();
    while let Some(cur) = frontier.pop() {
        for (child, node) in &state.nodes {
            if node.depends_on.iter().any(|dep| dep == cur) && seen.insert(child.clone()) {
                frontier.push(child);
            }
        }
    }
    let mut ids: Vec<_> = seen.into_iter().collect();
    ids.sort_unstable();
    ids
}

fn git_bytes_index(cwd: &Path, args: &[&str], index: Option<&Path>) -> Option<Vec<u8>> {
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(cwd).args(args);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index);
    }
    let out = cmd.output().ok()?;
    out.status.success().then_some(out.stdout)
}

fn git_bytes(cwd: &Path, args: &[&str]) -> Option<Vec<u8>> {
    git_bytes_index(cwd, args, None)
}

fn read_only_tree_diff(cwd: &Path, tree: &str) -> Option<(Vec<u8>, Vec<u8>)> {
    let scratch = std::env::temp_dir().join(artifacts::new_run_id("zori-handoff-index"));
    std::fs::create_dir_all(&scratch).ok()?;
    let index = scratch.join("index");
    let prepared = git_bytes_index(cwd, &["read-tree", tree], Some(&index)).is_some();
    if !prepared {
        let _ = std::fs::remove_dir_all(&scratch);
        return None;
    }

    let mut add = std::process::Command::new("git");
    add.arg("-C")
        .arg(cwd)
        .env("GIT_INDEX_FILE", &index)
        .args(["add", "-AN", "--", "."]);
    add.args(capture_exclude_pathspecs());
    let added = add.output().ok().is_some_and(|out| out.status.success());
    let result = added.then(|| {
        let numstat = git_bytes_index(
            cwd,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--numstat",
                "-z",
                tree,
                "--",
            ],
            Some(&index),
        );
        let names = git_bytes_index(
            cwd,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--name-status",
                "-z",
                tree,
                "--",
            ],
            Some(&index),
        );
        numstat.zip(names)
    });
    let _ = std::fs::remove_dir_all(&scratch);
    result.flatten()
}

fn parse_numstat_z(raw: &[u8]) -> (usize, u64, u64) {
    let mut files = 0usize;
    let mut added = 0u64;
    let mut deleted = 0u64;
    for rec in raw.split(|b| *b == 0).filter(|rec| !rec.is_empty()) {
        let text = String::from_utf8_lossy(rec);
        let mut parts = text.splitn(3, '\t');
        let a = parts.next().unwrap_or("0");
        let d = parts.next().unwrap_or("0");
        files += 1;
        added += a.parse::<u64>().unwrap_or(0);
        deleted += d.parse::<u64>().unwrap_or(0);
    }
    (files, added, deleted)
}

fn parse_name_status_z(raw: &[u8]) -> Vec<String> {
    let mut it = raw
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned());
    let mut out = Vec::new();
    while let Some(status) = it.next() {
        let Some(path) = it.next() else { break };
        let letter = status.chars().next().unwrap_or('?');
        out.push(format!("{letter} {path}"));
    }
    out
}

fn outputs_for<'a>(
    state: &crate::state::RunState,
    ids: impl IntoIterator<Item = &'a str>,
    allow_missing: &[String],
) -> HashMap<String, String> {
    ids.into_iter()
        .filter_map(|id| {
            let n = state.nodes.get(id)?;
            let output = if allow_missing.iter().any(|missing| missing == id) {
                missing_output(id)
            } else if n.status == TaskStatus::Done {
                n.output.clone()
            } else if n.optional && n.status.is_terminal() {
                missing_output(id)
            } else {
                return None;
            };
            Some((id.to_owned(), output))
        })
        .collect()
}

/// Refresh descendants after a node is re-executed. Completed downstream work
/// becomes `Stale` as before, but a skipped node that never ran may re-enter
/// ordinary admission once every dependency it still requires is satisfied.
/// Returns the skipped nodes transitioned back to `Pending`; callers launch
/// fresh scheduler workers for them because their original workers exited
/// when they first settled `Skipped`.
fn stale_descendants(
    state: &mut crate::state::RunState,
    id: &str,
    include_skipped: bool,
    allow_missing_by_node: &HashMap<String, Vec<String>>,
) -> Vec<String> {
    let descendants = downstream_ids(state, id);
    for child in &descendants {
        let n = state.nodes.get_mut(child).expect("descendant");
        if n.status == TaskStatus::Done {
            n.status = TaskStatus::Stale;
        }
    }
    let mut repaired = Vec::new();
    if include_skipped {
        for child in descendants {
            let n = state.nodes.get(&child).expect("descendant");
            if n.status != TaskStatus::Skipped {
                continue;
            }
            let empty = Vec::new();
            let allow_missing = allow_missing_by_node.get(&child).unwrap_or(&empty);
            if blocker_names_with_missing(state, &n.depends_on, allow_missing).is_empty() {
                let n = state.nodes.get_mut(&child).expect("descendant");
                n.status = TaskStatus::Pending;
                repaired.push(child);
            }
        }
        if !repaired.is_empty() {
            state.status = crate::state::RunStatus::Running;
        }
    }
    repaired
}

#[cfg(test)]
pub(crate) fn claim_node(emitter: &Emitter, id: &str, action: NodeAction) -> Result<(), String> {
    claim_node_with_missing(emitter, id, action, &[])
}

fn claim_node_with_missing(
    emitter: &Emitter,
    id: &str,
    action: NodeAction,
    allow_missing: &[String],
) -> Result<(), String> {
    emitter.mutate_control(|st| {
        let n = st.nodes.get(id).ok_or_else(|| format!("no node '{id}'"))?;
        let eligible = match action {
            NodeAction::Steer => matches!(
                n.status,
                TaskStatus::Done | TaskStatus::Stopped | TaskStatus::Failed
            ),
            NodeAction::Rerun => rerunnable(n.status),
            NodeAction::Failover => n.status == TaskStatus::Waiting,
        };
        if !eligible {
            return Err(format!(
                "node '{id}' is busy (now {}), try again",
                n.status.label()
            ));
        }
        if action == NodeAction::Steer && !resumable(&n.session) {
            return Err(format!("task '{id}' has no resumable session to steer"));
        }
        if matches!(action, NodeAction::Rerun | NodeAction::Failover) {
            let blockers = blocker_names_with_missing(st, &n.depends_on, allow_missing);
            if !blockers.is_empty() {
                return Err(format!(
                    "node '{id}' waits on unfinished dependencies: {}",
                    blockers.join(", ")
                ));
            }
        }
        if let Some(parent) = upstream_ids(st, id)
            .into_iter()
            .find(|dep| st.nodes.get(*dep).is_some_and(|p| p.status.is_active()))
        {
            return Err(format!(
                "node '{id}' waits on unfinished dependencies: {parent}"
            ));
        }
        // A failed producer may be repaired while consumers are still pending.
        // The consumer's readiness check and this claim share the admission lock.
        let retry = (action == NodeAction::Rerun && n.status == TaskStatus::Failed)
            || action == NodeAction::Failover;
        let busy: Vec<_> = downstream_ids(st, id)
            .into_iter()
            .filter(|child| {
                let status = st.nodes[child].status;
                status.is_active() || (status == TaskStatus::Pending && !retry)
            })
            .collect();
        if !busy.is_empty() {
            return Err(format!(
                "the run is still working downstream of '{id}': {} — wait for the flow to settle",
                busy.join(", ")
            ));
        }
        // Only once admission has passed every cheap control check, materialize
        // the terminal payload this rerun/steer is about to continue. If the
        // journal is unreadable the claim fails before Queued is published:
        // steering must never proceed while its human turn would have nowhere
        // truthful to be journaled.
        if st
            .nodes
            .get(id)
            .is_some_and(crate::state::detail_is_offloaded)
        {
            let run_dir = st
                .out_dir
                .clone()
                .ok_or_else(|| format!("run directory for '{id}' is not recorded"))?;
            let node = st.nodes.get_mut(id).expect("existence checked");
            crate::state::hydrate_node_detail(&run_dir, node).map_err(|e| {
                format!("cannot safely resume '{id}' before reading its detail journal: {e}")
            })?;
        }
        let node = st.nodes.get_mut(id).expect("claimed node");
        if matches!(action, NodeAction::Rerun | NodeAction::Failover) {
            // A rerun is always a fresh execution, possibly with a corrected
            // harness/model. Retire the old handle at claim time rather than
            // in reset_node after workspace/prompt preparation: an early
            // preparation failure or a stop while queued must not leave a
            // failed/stopped node steered through a session that belongs to
            // the previous configuration.
            node.session = None;
            node.detail_epoch = node.detail_epoch.saturating_add(1);
        }
        node.status = TaskStatus::Queued;
        Ok(())
    })
}

impl TrackedRun {
    /// Build the run and ensure its directories exist. `run_id` is the same id
    /// the caller put in the [`crate::state::RunState`].
    pub fn new(
        flow: Flow,
        plan: ExecutionPlan,
        extra_inputs: &[(String, String)],
        out_dir: PathBuf,
        sessions_dir: PathBuf,
    ) -> Result<Self> {
        std::fs::create_dir_all(&out_dir)
            .with_context(|| format!("creating run dir {}", out_dir.display()))?;
        std::fs::create_dir_all(&sessions_dir)
            .with_context(|| format!("creating sessions dir {}", sessions_dir.display()))?;
        // Absolute from here on. The executor hands this path to the agent CLI
        // (coddy `-sessions-dir`), which resolves it against ITS OWN process
        // cwd — and the runs root is often relative (`zori-runs`). A task in
        // its isolated work dir then grew a nested sessions tree under it, and
        // a `workspace: flow` task (a chat planner in the project folder)
        // would drop the sessions INTO the user's project. The dir exists now,
        // so `absolute` also canonicalises it.
        let sessions_dir = artifacts::absolute(&sessions_dir);
        let default_timeout = flow_default_timeout(&flow);
        let inputs = resolved_inputs(&flow, extra_inputs);
        let art = RunArtifacts::adopt(&out_dir, &flow, &plan, &inputs)?;
        let orchestration_parallel = flow
            .orchestration
            .as_ref()
            .filter(|o| o.mode != crate::config::OrchestrationMode::Manual)
            .and_then(|o| o.max_parallel);
        let parallelism = if flow.mode == crate::config::FlowMode::Crew {
            crate::config::ResolvedCrewConfig::from_flow(&flow)
                .max_parallel
                .clamp(1, Semaphore::MAX_PERMITS)
        } else {
            match (flow.max_parallel, orchestration_parallel) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => Semaphore::MAX_PERMITS,
            }
            .clamp(1, Semaphore::MAX_PERMITS)
        };
        Ok(TrackedRun {
            admission: Default::default(),
            stops_changed: Default::default(),
            permits: Arc::new(Semaphore::new(parallelism)),
            flow,
            plan,
            inputs,
            default_timeout,
            sessions_dir,
            out_dir,
            art,
            overrides: Arc::new(std::sync::RwLock::new(HashMap::new())),
            crew_workspace_override: Arc::new(std::sync::RwLock::new(None)),
            answers: Arc::new(tokio::sync::Notify::new()),
            operator_input_closed: Arc::new(AtomicBool::new(false)),
            unattended: false,
            canvas: Arc::new(StdMutex::new(None)),
            topology: Default::default(),
            stop_epoch: Arc::new(AtomicU64::new(0)),
            shutdown: StopFlag::default(),
            death_handlers: true,
            stop_nodes: Arc::new(StdMutex::new(HashMap::new())),
            control: None,
            #[cfg(test)]
            pre_spawn_probe: None,
        })
    }

    /// Let the caller handle signals and call `shutdown` before exiting.
    pub fn with_external_shutdown(mut self) -> Self {
        self.death_handlers = false;
        self
    }

    /// Attach a live control-plane handle (`zori ui`) so spawned nodes receive
    /// `ZORI_ENDPOINT` and ephemeral scoped `ZORI_TOKEN` credentials.
    pub fn with_control(mut self, control: Option<crate::control::RunControl>) -> Self {
        self.control = control;
        self
    }

    /// Force unattended supervision when the terminal has no interactive input.
    pub fn with_unattended(mut self, unattended: bool) -> Self {
        self.unattended = unattended;
        self
    }

    /// Wake parked nodes when the terminal can no longer read an answer.
    pub fn close_operator_input(&self) {
        self.operator_input_closed.store(true, Ordering::Relaxed);
        self.answers.notify_waiters();
    }

    /// The current stop epoch: a drive captures this at entry and every
    /// admission it takes is checked against it.
    pub(crate) fn epoch(&self) -> u64 {
        self.stop_epoch.load(Ordering::SeqCst)
    }

    /// Interrupt every attempt because the supervising process is going away.
    /// This deliberately uses the stop machinery (so child process groups are
    /// killed and the watchdog never retries), while keeping a distinct cause
    /// for artifacts and transcripts. Unlike an operator stop it is terminal
    /// for this in-memory driver: no later admission may spawn work.
    pub fn shutdown(&self) {
        self.shutdown.fire();
        self.stop_run();
    }

    pub(crate) fn shutdown_in_progress(&self) -> bool {
        self.shutdown.is_fired()
    }

    fn stop_reason(&self) -> &'static str {
        if self.shutdown_in_progress() {
            "interrupted by zori shutdown"
        } else {
            "stopped by operator"
        }
    }

    /// Stop the whole run (D12): bump the epoch so every pending admission is
    /// denied, and fire every live node flag so in-flight attempts kill their
    /// child groups. One-shot per drive — a rerun or steer captures the new
    /// epoch and runs cleanly.
    pub fn stop_run(&self) {
        let flags = self.stop_nodes.lock().expect("stop flags");
        self.stop_epoch.fetch_add(1, Ordering::SeqCst);
        for flag in flags.values() {
            flag.fire();
        }
        self.stops_changed.notify_waiters();
    }

    /// Stop one node. Fires the flag the node's current attempt selects on;
    /// on a `Pending` node it plants a fired flag the next admission consumes
    /// (the node settles `Stopped` without spawning). A stop belongs to the
    /// attempt it interrupted: the flag is consumed at admission/settle, so a
    /// later rerun starts with a clean flag.
    pub fn stop_node(&self, id: &str) {
        self.stop_nodes
            .lock()
            .expect("stop flags")
            .entry(id.to_string())
            .or_default()
            .fire();
        self.stops_changed.notify_waiters();
    }

    /// Check and deliver an operator stop in the same transaction as claims.
    pub(crate) fn request_node_stop(&self, emitter: &Emitter, id: &str) -> Result<()> {
        let _admission = self.admission.lock().expect("admission lock");
        let state = emitter.persistence_snapshot();
        let node = state
            .nodes
            .get(id)
            .ok_or_else(|| anyhow!("no node '{id}'"))?;
        anyhow::ensure!(
            !node.status.is_terminal(),
            "node '{id}' is {}, nothing to stop",
            node.status.label()
        );
        self.stop_node(id);
        Ok(())
    }

    /// Gate one execution attempt on the operator's stop flags. Returns the
    /// [`StopSet`] the attempt selects on, or `None` when a stop was already
    /// waiting for it — a node-stop planted while `Pending`, or a run-stop
    /// newer than the caller's `epoch`. The consumed flag is removed so the
    /// next admission (a rerun) starts clean.
    pub(super) fn admit(&self, id: &str, epoch: u64) -> Option<StopSet> {
        let mut map = self.stop_nodes.lock().expect("stop flags");
        if self.shutdown_in_progress()
            || self.epoch() != epoch
            || map.get(id).is_some_and(|f| f.is_fired())
        {
            map.remove(id);
            return None;
        }
        let node = map.entry(id.to_string()).or_default().clone();
        Some(StopSet {
            node,
            epoch,
            stop_epoch: self.stop_epoch.clone(),
            shutdown: self.shutdown.clone(),
        })
    }

    /// Retire the stop flag before publishing the node's terminal state, so
    /// a subsequent claim always starts with a clean flag.
    pub(crate) fn disarm(&self, id: &str) {
        self.stop_nodes.lock().expect("stop flags").remove(id);
    }

    pub(crate) fn node_stop_flag(&self, id: &str) -> StopFlag {
        self.stop_nodes
            .lock()
            .expect("stop flags")
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    /// Construct a fresh [`StopSet`] for one Crew member invocation, clearing
    /// any previously consumed per-node stop flag first.
    pub(crate) fn crew_stop_set(&self, member: &str) -> StopSet {
        let mut map = self.stop_nodes.lock().expect("stop flags");
        let node = StopFlag::default();
        map.insert(member.to_string(), node.clone());
        StopSet {
            node,
            epoch: self.epoch(),
            stop_epoch: self.stop_epoch.clone(),
            shutdown: self.shutdown.clone(),
        }
    }

    pub(crate) fn shutdown_flag(&self) -> StopFlag {
        self.shutdown.clone()
    }

    pub(crate) fn is_unattended(&self) -> bool {
        self.unattended
    }

    /// Manifest reason for an attempt that was stopped before it started:
    /// a supervisor shutdown is accounted separately from the operator's stop.
    fn stopped_before_execution(&self) -> String {
        core::stopped_before_execution(self.shutdown_in_progress())
    }

    /// The task as it should run *now*: the operator's edit if one was
    /// registered, else the boot-time spec. Every execution path (first run,
    /// rerun, rerun-stale) resolves through here, so a fix applied between
    /// attempts is never silently lost.
    pub fn task(&self, id: &str) -> Option<Task> {
        if self.is_removed(id) {
            return None;
        }
        if let Some(t) = self.overrides.read().expect("overrides lock").get(id) {
            return Some(t.clone());
        }
        let topo = self.topology.read().expect("topology lock");
        topo.added
            .iter()
            .chain(self.flow.tasks.iter())
            .find(|t| t.id == id)
            .cloned()
    }

    /// Every task reachable from the judge's `depends_on` — direct arms plus
    /// their ancestors, so pipeline-arm members (`arm:` cones) resolve.
    pub(crate) fn derby_arm_tasks(&self, task: &Task) -> BTreeMap<String, Task> {
        let mut out = BTreeMap::new();
        let mut stack: Vec<String> = task.depends_on.clone();
        while let Some(id) = stack.pop() {
            if out.contains_key(&id) {
                continue;
            }
            if let Some(t) = self.task(&id) {
                stack.extend(t.depends_on.iter().cloned());
                out.insert(id, t);
            }
        }
        out
    }

    /// Register an operator edit for the task with this id (which must already
    /// exist in the plan — the console validates that before calling).
    pub fn override_task(&self, task: Task) {
        self.overrides
            .write()
            .expect("overrides lock")
            .insert(task.id.clone(), task);
    }

    /// The flow as it runs now (boot spec with all edits applied) — the shape
    /// to persist, so a reloaded run keeps the fixes.
    pub fn effective_flow(&self) -> Flow {
        let mut f = self.flow.clone();
        f.tasks = self.tasks();
        if let Some(mode) = *self
            .crew_workspace_override
            .read()
            .expect("crew workspace override lock")
        {
            f.crew
                .get_or_insert_with(crate::config::CrewConfig::default)
                .workspace = Some(mode);
        }
        f
    }

    /// Record a live Crew workspace migration so future effective-flow reads
    /// and flow.yml persistence cannot silently revert it.
    pub fn set_crew_workspace_override(&self, mode: crate::config::CrewWorkspaceMode) {
        *self
            .crew_workspace_override
            .write()
            .expect("crew workspace override lock") = Some(mode);
    }

    /// Combine the live `# Zori team context` block (when enabled for this
    /// task) with its resolved `# Skill:` sections. Skipped for raw `prompt`
    /// data nodes and blind Derby judges.
    fn team_context_and_skills(
        &self,
        emitter: &Emitter,
        task: &Task,
        has_worktree: bool,
        harness_id: &str,
        is_derby: bool,
    ) -> Result<Option<String>> {
        let skills = skill_block(&self.flow, task)?;
        if harness_id == "prompt" || is_derby {
            return Ok(skills);
        }
        let effective_skills = crate::skills::effective(&self.flow, task);
        if !crate::team::should_inject_team_context(&self.flow, task, &effective_skills) {
            return Ok(skills);
        }
        let ws_label = if has_worktree {
            "isolated git worktree"
        } else if task.workspace == Some(Workspace::Flow) {
            "shared flow workspace"
        } else {
            "isolated task directory"
        };
        // Team context is graph/status/message metadata plus task specs; it
        // never renders node payloads, so it must not hydrate neighbour journals.
        let snap = emitter.persistence_snapshot();
        let effective_flow = crate::team::with_runtime_inputs(&self.effective_flow(), &self.inputs);
        let team_md = crate::team::build_team_context_with_control(
            &snap,
            &effective_flow,
            &task.id,
            Some(ws_label),
            self.control.is_some(),
        )
        .map(|ctx| ctx.to_markdown());
        match (team_md, skills) {
            (Some(team), Some(sk)) => Ok(Some(format!("{team}\n{sk}"))),
            (Some(team), None) => Ok(Some(team)),
            (None, sk) => Ok(sk),
        }
    }

    fn detail_scan_ids(task: &Task) -> Vec<String> {
        let mut ids = task.depends_on.clone();
        ids.push(task.id.clone());
        ids.sort();
        ids.dedup();
        ids
    }

    /// Detail hydration ids for a derby node: the judge plus its arms and
    /// every pipeline member inside those arms, so stage evidence resolves.
    fn derby_scan_ids(&self, task: &Task) -> Vec<String> {
        let mut ids = Self::detail_scan_ids(task);
        let arm_tasks = self.derby_arm_tasks(task);
        for dep in &task.depends_on {
            ids.extend(crate::derby::arm_member_ids(dep, &arm_tasks));
        }
        ids.sort();
        ids.dedup();
        ids
    }

    /// The outputs map used to render a node's `in`/`out`: completed nodes give
    /// their stdout; a missing best-effort output resolves to a placeholder.
    /// Other unmet references are render errors.
    #[cfg(test)]
    pub(super) fn outputs_snapshot(&self, emitter: &Emitter) -> HashMap<String, String> {
        let snap = emitter.snapshot();
        outputs_for(&snap, snap.nodes.keys().map(String::as_str), &[])
    }

    fn dependency_outputs(&self, emitter: &Emitter, id: &str) -> Result<HashMap<String, String>> {
        let graph = emitter.persistence_snapshot();
        let upstream: Vec<String> = upstream_ids(&graph, id)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let allow_missing = self
            .task(id)
            .map(|task| task.allow_missing)
            .unwrap_or_default();
        let snap = emitter.try_snapshot_hydrating(upstream.iter().map(String::as_str))?;
        Ok(outputs_for(
            &snap,
            upstream.iter().map(String::as_str),
            &allow_missing,
        ))
    }

    #[cfg(test)]
    pub(super) fn blocked(&self, emitter: &Emitter, task: &Task) -> bool {
        !blocker_names(&emitter.snapshot(), &task.depends_on).is_empty()
    }

    /// Use the plan's ordering for the initial scan and event output. Readiness
    /// is evaluated against the live graph, so independent branches can advance
    /// while a different branch waits on an operator or a live-wired input.
    pub async fn run_all(&self, emitter: &Emitter) {
        if self.death_handlers {
            install_death_handlers();
        }
        self.run_all_at_epoch(emitter, self.epoch()).await;
    }

    pub(crate) async fn run_all_at_epoch(&self, emitter: &Emitter, epoch: u64) {
        let mut workers = tokio::task::JoinSet::new();
        for (li, level) in self.plan.levels.iter().enumerate() {
            emitter.emit(RunEvent::Level(li, level));
            for id in level {
                let (tracked, emitter, id) = (self.clone(), emitter.clone(), id.clone());
                workers.spawn(async move { tracked.launch_at_epoch(&emitter, &id, epoch).await });
            }
        }
        while let Some(result) = workers.join_next().await {
            if let Err(e) = result {
                eprintln!("scheduler worker died: {e}");
            }
        }
    }

    /// Boot and live-added nodes use the same readiness check. Subscribe
    /// before checking so edits and completions cannot leave a waiter asleep.
    pub async fn launch(&self, emitter: &Emitter, id: &str) {
        self.launch_at_epoch(emitter, id, self.epoch()).await;
    }

    pub(crate) async fn launch_at_epoch(&self, emitter: &Emitter, id: &str, epoch: u64) {
        let mut rx = emitter.subscribe();
        loop {
            let stop = self.stops_changed.notified();
            tokio::pin!(stop);
            stop.as_mut().enable();
            let ready = {
                let _admission = self.admission.lock().expect("admission lock");
                let snap = emitter.persistence_snapshot();
                let Some(n) = snap.nodes.get(id) else { return };
                if n.status != TaskStatus::Pending {
                    return;
                }
                // A supervisor shutdown denies like a run stop: the node never
                // ran, so it settles `Stopped` with the shutdown cause.
                let stopped = self.shutdown_in_progress()
                    || self.epoch() != epoch
                    || self
                        .stop_nodes
                        .lock()
                        .expect("stop flags")
                        .get(id)
                        .is_some_and(StopFlag::is_fired);
                let deps_terminal = n.depends_on.iter().all(|dep| {
                    snap.nodes
                        .get(dep)
                        .is_none_or(|parent| parent.status.is_terminal())
                });
                if stopped || (deps_terminal && !self.is_held_by_orchestration(&snap, id)) {
                    let Some(task) = self.task(id) else { return };
                    let blockers =
                        blocker_names_with_missing(&snap, &n.depends_on, &task.allow_missing)
                            .join(", ");
                    emitter.set_status(id, TaskStatus::Queued);
                    Some((task, blockers, stopped))
                } else {
                    None
                }
            };
            if let Some((task, blockers, stopped)) = ready {
                let claim = NodeClaim {
                    id: id.to_owned(),
                    epoch,
                };
                if !stopped && !blockers.is_empty() {
                    self.record_no_execution(
                        emitter,
                        &task,
                        TaskStatus::Skipped,
                        &format!("skipped: unfinished dependencies: {blockers}"),
                    );
                    self.finish_node(emitter, &claim, TaskStatus::Skipped, None, false);
                } else {
                    let mode = match self.initial_mode_for_task(emitter, &task) {
                        Ok(mode) => mode,
                        Err(e) => {
                            let reason = format!("loading upstream detail: {e:#}");
                            self.record_no_execution(emitter, &task, TaskStatus::Failed, &reason);
                            self.finish_node(emitter, &claim, TaskStatus::Failed, Some(&e), false);
                            return;
                        }
                    };
                    let _ = self.drive(emitter, claim, task, mode, false).await;
                }
                return;
            }
            tokio::select! {
                _ = &mut stop => {}
                _ = rx.recv() => {}
            }
        }
    }

    /// Attach saved turns from older runs when this harness has since opted
    /// into transcript chat. Only reuse an unambiguous, completed attempt.
    pub(crate) fn restore_transcript_chats(&self, state: &mut crate::state::RunState) {
        let manifest = self.art.manifest.snapshot();
        for node in state
            .nodes
            .values_mut()
            .filter(|n| n.status == TaskStatus::Done && n.session.is_none())
        {
            let Some(task) = self.task(&node.id) else {
                continue;
            };
            if task.harness != node.harness
                || !connector_for(&self.flow, &task).is_ok_and(|c| c.transcript_chat)
            {
                continue;
            }
            let Some(entry) = manifest.tasks.get(&node.id) else {
                continue;
            };
            let digest =
                match crate::state::detail_output_sha256_for_recovery(self.art.dirs.root(), node) {
                    Ok(digest) => digest,
                    Err(e) => {
                        eprintln!(
                            "warning: reading transcript-chat output for '{}': {e}",
                            node.id
                        );
                        continue;
                    }
                };
            let mut matches = entry.attempts.iter().filter(|(_, a)| {
                a.status == "done" && a.out.as_ref().is_some_and(|o| o.sha256 == digest)
            });
            if let Some((nonce, _)) = matches.next() {
                if matches.next().is_none()
                    && self
                        .art
                        .dirs
                        .attempt_dir(&node.id, nonce)
                        .join("prompt.txt")
                        .is_file()
                {
                    node.session = Some(SessionRef::Transcript {
                        attempt: nonce.clone(),
                    });
                }
            }
        }
    }

    /// Remember the operator's live canvas, sent with a chat turn. Only an
    /// actual graph overwrites it — a turn that omits the field (an older
    /// client, or a steer of a non-chat node) must not wipe a board we already
    /// know, so the planner keeps seeing the last real state.
    fn set_canvas(&self, graph: Option<serde_json::Value>) {
        if let Some(g) = graph {
            *self.canvas.lock().unwrap_or_else(|p| p.into_inner()) = Some(g);
        }
    }

    /// The canvas block appended to the planner's next prompt, or empty when no
    /// operator has sent a board yet. `pos` is stripped: it is pure layout the
    /// model cannot act on, and dropping it keeps the block small. The wording
    /// says plainly that the operator may have edited this by hand, so the
    /// agent builds on it instead of proposing the graph still in its session.
    fn graph_context(&self) -> String {
        let value = self
            .canvas
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        canvas_prompt(value)
    }

    /// Reserve ownership before the UI acknowledges the operation or edits
    /// its task spec. All other entries use the same state-based claim.
    pub(crate) fn claim_manual(
        &self,
        emitter: &Emitter,
        id: &str,
        action: NodeAction,
    ) -> Result<NodeClaim> {
        let _admission = self.admission.lock().expect("admission lock");
        self.claim_manual_locked(emitter, id, action)
    }

    /// [`claim_manual`](Self::claim_manual) with admission already held. The
    /// control plane uses this to make validation, handoff capture, claiming
    /// and task-override application one serialization point.
    pub(crate) fn claim_manual_locked(
        &self,
        emitter: &Emitter,
        id: &str,
        action: NodeAction,
    ) -> Result<NodeClaim> {
        let epoch = self.epoch();
        let allow_missing = self
            .task(id)
            .map(|task| task.allow_missing)
            .unwrap_or_default();
        claim_node_with_missing(emitter, id, action, &allow_missing).map_err(anyhow::Error::msg)?;
        Ok(NodeClaim {
            id: id.to_owned(),
            epoch,
        })
    }

    /// Claim a manual handoff continuation and capture its evidence in the
    /// same admission transaction. Otherwise a steer that slips in between the
    /// control-plane precheck and the claim can finish first, after which the
    /// continuation would silently package the pre-steer output as its handoff.
    /// [`claim_manual_continue`](Self::claim_manual_continue) with admission
    /// already held.
    pub(crate) fn claim_manual_continue_locked(
        &self,
        emitter: &Emitter,
        id: &str,
    ) -> Result<(NodeClaim, NodeHandoff)> {
        let prior = NodeHandoff::capture(emitter, id)?.ok_or_else(|| anyhow!("no node '{id}'"))?;
        let claim = self.claim_manual_locked(emitter, id, NodeAction::Rerun)?;
        Ok((claim, prior))
    }

    /// Steer a finished node: append the human turn, resume the node's session
    /// with it, record the agent's reply, and mark downstream nodes `Stale` so
    /// the human re-runs them (their input just changed). The steering turn is
    /// recorded even if the resume fails, so the transcript tells the truth.
    pub async fn steer(
        &self,
        emitter: &Emitter,
        id: &str,
        text: &str,
        graph: Option<serde_json::Value>,
    ) -> Result<()> {
        anyhow::ensure!(!text.trim().is_empty(), "empty message");
        let claim = self.claim_manual(emitter, id, NodeAction::Steer)?;
        self.steer_claimed(emitter, claim, text, graph, "").await
    }

    pub(crate) async fn steer_claimed(
        &self,
        emitter: &Emitter,
        claim: NodeClaim,
        text: &str,
        graph: Option<serde_json::Value>,
        context: &str,
    ) -> Result<()> {
        let task = self.task(&claim.id).expect("claimed task");
        let session = emitter.persistence_snapshot().nodes[&claim.id]
            .session
            .clone()
            .expect("steer admitted with a session");
        self.set_canvas(graph);
        emitter.append_turn(&claim.id, Role::Human, text);
        let prompt = format!("{text}{}{context}", self.graph_context());
        self.drive(
            emitter,
            claim,
            task,
            ExecMode::Resume(session, prompt),
            true,
        )
        .await
    }

    pub async fn rerun(&self, emitter: &Emitter, id: &str) -> Result<()> {
        let claim = self.claim_manual(emitter, id, NodeAction::Rerun)?;
        self.rerun_claimed(emitter, claim).await
    }

    pub(crate) async fn rerun_claimed(&self, emitter: &Emitter, claim: NodeClaim) -> Result<()> {
        let task = self.task(&claim.id).expect("claimed task");
        let mode = match self.initial_mode_for_task(emitter, &task) {
            Ok(mode) => mode,
            Err(e) => {
                self.finish_node(emitter, &claim, TaskStatus::Failed, Some(&e), false);
                return Err(e);
            }
        };
        self.drive(emitter, claim, task, mode, true).await
    }

    /// Continue a terminal node in a fresh agent session while retaining its
    /// workspace. This is the cross-harness/model repair path: the new CLI may
    /// not be able to resume the old process session, so zori transfers the
    /// final output, diagnostics, recent transcript, and artifact pointers in
    /// the prompt instead of pretending the sessions are compatible.
    pub(crate) fn continue_claimed<'a>(
        &'a self,
        emitter: &'a Emitter,
        claim: NodeClaim,
        prior: NodeHandoff,
    ) -> futures_util::future::BoxFuture<'a, Result<()>> {
        async move {
            let task = self.task(&claim.id).expect("claimed task");
            let context = self.handoff_context(&task, &prior);
            let handoff_from =
                prior
                    .failure
                    .as_ref()
                    .map(|failure| crate::artifacts::HandoffFrom {
                        harness: prior.harness.clone(),
                        model: prior.model.clone(),
                        class: failure.class,
                    });
            let mode = ExecMode::Handoff {
                outputs: self.dependency_outputs(emitter, &task.id)?,
                operator_context: Some(context),
                handoff_from,
            };
            self.drive(emitter, claim, task, mode, true).await
        }
        .boxed()
    }

    fn latest_attempt_dir(&self, id: &str) -> Option<(String, PathBuf)> {
        let manifest = self.art.manifest.snapshot();
        let (nonce, _) =
            manifest
                .tasks
                .get(id)?
                .attempts
                .iter()
                .max_by_key(|(nonce, attempt)| {
                    // Attempt timestamps are whole seconds and rapid watchdog
                    // retries often tie. Use the attempt directory's mtime as the
                    // tiebreaker rather than BTreeMap's lexical nonce order
                    // (`r0-10` sorts before `r0-2`).
                    let modified = std::fs::metadata(self.art.dirs.attempt_dir(id, nonce))
                        .and_then(|meta| meta.modified())
                        .ok();
                    (
                        attempt.ended_at.or(attempt.started_at).unwrap_or(0),
                        modified,
                    )
                })?;
        Some((nonce.clone(), self.art.dirs.attempt_dir(id, nonce)))
    }

    /// Best-effort Git evidence for a handoff brief. This is intentionally
    /// read-only and forgiving: a missing repository, a removed tree object or
    /// a non-Git scratch workspace must never make the continuation itself
    /// fail — the section is simply omitted or reduced.
    fn workspace_handoff_context(&self, task: &Task) -> Option<String> {
        use std::fmt::Write as _;

        let task_dir = self.art.dirs.task_dir(&task.id);
        let recorded_cwd = self.latest_attempt_dir(&task.id).and_then(|(nonce, _)| {
            self.art
                .manifest
                .snapshot()
                .tasks
                .get(&task.id)?
                .attempts
                .get(&nonce)?
                .cwd
                .clone()
        });
        let provenance_cwd = std::fs::read(task_dir.join("worktree.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
            .and_then(|json| json.get("path")?.as_str().map(PathBuf::from));
        let cwd = recorded_cwd.or(provenance_cwd).or_else(|| {
            (task.workspace == Some(crate::config::Workspace::Flow)).then(|| {
                task.cwd
                    .as_deref()
                    .or(self.flow.cwd.as_deref())
                    .map(artifacts::absolute)
                    .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
            })
        })?;
        git_bytes(&cwd, &["rev-parse", "--show-toplevel"])?;

        let post_deps = std::fs::read_to_string(task_dir.join("post-deps.tree"))
            .ok()
            .map(|tree| tree.trim().to_string())
            .filter(|tree| !tree.is_empty());
        let base = std::fs::read_to_string(task_dir.join("base"))
            .ok()
            .map(|base| base.trim().to_string())
            .filter(|base| !base.is_empty());
        let mut out = String::new();
        if let Some(tree) = post_deps.or(base) {
            let (numstat, names) = read_only_tree_diff(&cwd, &tree)?;
            let (files, added, deleted) = parse_numstat_z(&numstat);
            let mut paths = parse_name_status_z(&names);
            let _ = writeln!(
                out,
                "- base/post-dependency tree: `{}`; uncommitted changes vs. it: {files} files, +{added}/−{deleted}",
                tree
            );
            if files == 0 {
                out.push_str(
                    "- no uncommitted changes were captured against the post-dependency tree
",
                );
            } else {
                let omitted = paths.len().saturating_sub(40);
                paths.truncate(40);
                let _ = writeln!(out, "  {}", paths.join(" · "));
                if omitted > 0 {
                    let _ = writeln!(out, "  … {omitted} more paths");
                }
            }
        } else {
            let status = git_bytes(&cwd, &["status", "--short"])?;
            let lines: Vec<&str> = status
                .split(|b| *b == b'\n')
                .map(|line| std::str::from_utf8(line).unwrap_or("").trim_end())
                .filter(|line| !line.is_empty())
                .collect();
            if lines.is_empty() {
                out.push_str(
                    "- working tree is clean
",
                );
            } else {
                let _ = writeln!(
                    out,
                    "- working tree status: {} entr{}",
                    lines.len(),
                    if lines.len() == 1 { "y" } else { "ies" }
                );
                let omitted = lines.len().saturating_sub(40);
                for line in lines.iter().take(40) {
                    let _ = writeln!(out, "  {line}");
                }
                if omitted > 0 {
                    let _ = writeln!(out, "  … {omitted} more entries");
                }
            }
        }
        out.push_str(
            "- these are the previous agent's partial edits — review and keep what is correct
",
        );
        Some(out)
    }

    fn handoff_attempt_history(&self, task: &Task) -> String {
        use std::fmt::Write as _;

        let manifest = self.art.manifest.snapshot();
        let Some(entry) = manifest.tasks.get(&task.id) else {
            return String::new();
        };
        let mut attempts: Vec<_> = entry.attempts.iter().collect();
        attempts.sort_by_key(|(nonce, attempt)| {
            (
                attempt.details.seq.unwrap_or(0),
                attempt.ended_at.or(attempt.started_at).unwrap_or(0),
                (*nonce).clone(),
            )
        });
        if attempts.is_empty() {
            return String::new();
        }
        let start = attempts.len().saturating_sub(6);
        let mut out = String::from("- attempts: ");
        if start > 0 {
            let _ = write!(out, "[… {start} earlier attempts omitted …] ");
        }
        let mut parts = Vec::new();
        for (nonce, attempt) in attempts.iter().skip(start) {
            let duration = match (attempt.started_at, attempt.ended_at) {
                (Some(start), Some(end)) if end >= start => format!(", {}s", end - start),
                _ => String::new(),
            };
            let class = attempt
                .details
                .failure
                .as_ref()
                .map(|failure| format!(" ({}{})", failure.class.as_str(), duration))
                .unwrap_or_else(|| duration.clone());
            let summary = attempt
                .details
                .failure
                .as_ref()
                .map(|failure| format!(": {}", failure.summary))
                .unwrap_or_default();
            parts.push(format!("`{nonce}` {}{}{}", attempt.status, class, summary));
        }
        out.push_str(&parts.join("; "));
        out.push('\n');
        out
    }

    fn handoff_context(&self, task: &Task, prior: &NodeHandoff) -> String {
        use std::fmt::Write as _;

        let old_pair = pair_label(&prior.harness, prior.model.as_deref());
        let new_pair = pair_label(&task.harness, task.model.as_deref());
        let instruction = "Continue the existing work rather than starting over: inspect the current directory first, preserve useful partial changes, finish the assignment, and report what changed.";
        let mut text = format!(
            "# Zori continuation handoff\n\
            This node previously ran as `{old_pair}` and ended `{}`. It is now continuing as `{new_pair}` in the SAME workspace. A fresh agent session is being used because sessions are harness/model-specific; Zori has transferred the prior context explicitly. {instruction}\n\n",
            prior.status.label(),
        );
        if let Some(failure) = &prior.failure {
            text.push_str("\n## Why the previous agent stopped\n");
            let _ = writeln!(
                text,
                "- class: `{}` — {}",
                failure.class.as_str(),
                failure.class.explanation()
            );
            let _ = writeln!(text, "- cause: {}", failure.summary);
            if let Some(retry_after) = failure.retry_after {
                let _ = writeln!(
                    text,
                    "- provider signalled a retry/reset no earlier than Unix time {retry_after}"
                );
            }
            let history = self.handoff_attempt_history(task);
            if !history.is_empty() {
                text.push_str(&history);
            }
            if !failure.class.allows_same_pair_retry() {
                let _ = writeln!(
                    text,
                    "- zori did not spend another same-pair retry: `{}` cannot be fixed by restarting the same harness/model",
                    failure.class.as_str()
                );
            }
        }

        if let Some(workspace) = self.workspace_handoff_context(task) {
            text.push_str("\n## Workspace state at handoff\n");
            text.push_str(&workspace);
        }

        text.push_str("\n## What to do\n");
        if let Some(failure) = &prior.failure {
            text.push_str(match failure.class {
                crate::watchdog::FailureClass::ProviderQuota
                | crate::watchdog::FailureClass::ProviderAccount => {
                    "- Continue the same task rather than re-diagnosing the provider failure; preserve correct partial edits, finish the assignment, and report what changed.\n"
                }
                crate::watchdog::FailureClass::Incomplete => {
                    "- Finish the interrupted work and produce the final report; do not restart pieces that are already correct in the workspace.\n"
                }
                crate::watchdog::FailureClass::ContentPolicy => {
                    "- Rephrase or narrow the approach so it stays within provider policy while preserving the legitimate goal of the task.\n"
                }
                crate::watchdog::FailureClass::Config | crate::watchdog::FailureClass::Workspace => {
                    "- Inspect the workspace/configuration carefully before editing; if the operator corrected the cause, continue the task without discarding useful partial work.\n"
                }
                _ => {
                    "- Continue the existing work, preserve correct partial edits, finish the assignment, and report what changed.\n"
                }
            });
        } else {
            text.push_str("- Continue the existing work, preserve correct partial edits, finish the assignment, and report what changed.\n");
        }

        text.push_str("\n## Workspace and artifacts\n");
        text.push_str("- Current working directory: the preserved workspace for this node. Do not discard or reset existing files.\n");
        let _ = writeln!(
            text,
            "- Task artifact directory: `{}`",
            self.art.dirs.task_dir(&task.id).display()
        );
        if let Some((nonce, dir)) = self.latest_attempt_dir(&task.id) {
            let _ = writeln!(
                text,
                "- Latest prior attempt `{nonce}`: `{}` (`prompt.txt`, `out.txt`, `err.txt`, `meta.json`)",
                dir.display()
            );
        } else {
            text.push_str("- No prior attempt artifacts were recorded.\n");
        }
        if let Some(session) = &prior.session {
            if let Ok(encoded) = serde_json::to_string(session) {
                let _ = writeln!(text, "- Prior session handle: `{encoded}`");
            }
        }

        text.push_str("\n## Previous final or partial output\n");
        if prior.output.trim().is_empty() {
            text.push_str("(no final output was captured)\n");
        } else {
            text.push_str(&tail_text(prior.output.trim(), 12_000));
            text.push('\n');
        }
        if !prior.stderr.trim().is_empty() {
            text.push_str("\n## Previous stderr / diagnostics\n");
            text.push_str(&tail_text(prior.stderr.trim(), 4_000));
            text.push('\n');
        }

        let output = prior.output.trim();
        let relevant: Vec<_> = prior
            .turns
            .iter()
            .filter(|turn| !turn.text.trim().is_empty() && turn.text.trim() != output)
            .collect();
        if !relevant.is_empty() {
            text.push_str("\n## Recent transcript before continuation\n");
            let start = relevant.len().saturating_sub(10);
            if start > 0 {
                let _ = writeln!(text, "[… {} earlier turns omitted …]", start);
            }
            for turn in relevant.iter().skip(start) {
                let role = match turn.role {
                    Role::Agent => "agent",
                    Role::Human => "operator",
                    Role::System => "zori",
                };
                let _ = writeln!(text, "[{role}] {}", tail_text(turn.text.trim(), 1_500));
            }
        }
        text
    }

    /// A from-scratch brief: only the task's own upstream outputs, plus any
    /// operator context a watchdog fresh retry carries (manual runs send none).
    fn first_run(
        &self,
        emitter: &Emitter,
        id: &str,
        operator_context: Option<String>,
    ) -> Result<ExecMode> {
        Ok(ExecMode::FirstRun {
            outputs: self.dependency_outputs(emitter, id)?,
            operator_context,
        })
    }

    /// Choose the first execution mode for a fresh node. A `continues` edge
    /// resumes the previous iteration's session when the harness is unchanged
    /// and the handle is resumable; otherwise zori starts a self-contained
    /// fresh session with the continuation brief.
    pub(super) fn initial_mode_for_task(&self, emitter: &Emitter, task: &Task) -> Result<ExecMode> {
        if let Some(previous) = task.continues.as_deref() {
            let snap = emitter.persistence_snapshot();
            if let Some(prev_node) = snap.nodes.get(previous) {
                if prev_node.harness == task.harness && resumable(&prev_node.session) {
                    if let Some(session) = prev_node.session.clone() {
                        return Ok(ExecMode::Continue {
                            source_node: previous.to_string(),
                            session,
                            outputs: self.dependency_outputs(emitter, &task.id)?,
                            operator_context: None,
                        });
                    }
                }
            }
            // No usable same-harness session: this is still a continuation,
            // not an ordinary first run. Build the fresh-session brief with
            // the original assignment and the previous iteration's output so
            // the new agent does not lose the evidence the reviewer saw.
            let placeholder = ExecMode::Continue {
                source_node: previous.to_string(),
                session: SessionRef::Opaque {
                    detail: "continuation source is not resumable".into(),
                },
                outputs: self.dependency_outputs(emitter, &task.id)?,
                operator_context: None,
            };
            return self.continue_fallback_mode(emitter, task, &placeholder);
        }
        self.first_run(emitter, &task.id, None)
    }

    /// Render the follow-up carried into a continued session. It intentionally
    /// names the NEW worktree: CLI sessions often remember their original cwd,
    /// and the agent must edit the fresh iteration workspace rather than the
    /// previous iteration's retained tree.
    fn continuation_message(
        &self,
        task: &Task,
        outputs: &HashMap<String, String>,
        ctx: &PromptCtx,
        operator_context: Option<&str>,
        skills: Option<&str>,
        cwd: &Path,
    ) -> Result<String> {
        let rendered = render_prompt(task, &self.inputs, outputs, ctx, operator_context, skills)?;
        Ok(format!(
            "# Zori continuation workspace\nYou are continuing an earlier agent session, but this iteration has a fresh workspace. Work only in `{}` (not the previous iteration's directory); it already contains the upstream patches.\n\n{}",
            cwd.display(),
            rendered
        ))
    }

    /// Rebuild a continuation as a fresh, self-contained prompt when session
    /// resume itself fails. The current task brief already carries the review
    /// findings; this context restores the original assignment and the prior
    /// iteration's reply so no evidence is lost.
    pub(super) fn continue_fallback_mode(
        &self,
        emitter: &Emitter,
        task: &Task,
        mode: &ExecMode,
    ) -> Result<ExecMode> {
        let ExecMode::Continue {
            source_node,
            operator_context,
            ..
        } = mode
        else {
            return self.first_run(emitter, &task.id, None);
        };
        let snap = emitter.try_snapshot_hydrating([source_node.as_str()])?;
        let mut context = String::new();
        if let Some(source_task) = self.task(source_node) {
            context.push_str("# Original task from the first iteration\n");
            context.push_str(source_task.in_text().trim());
            context.push_str("\n\n");
        }
        if let Some(source) = snap.nodes.get(source_node) {
            context.push_str(&format!("# Previous iteration ({source_node})\n"));
            context.push_str(source.output.trim());
            context.push_str("\n\n");
        }
        if let Some(extra) = operator_context.as_deref() {
            context.push_str(extra);
            context.push('\n');
        }
        Ok(ExecMode::FirstRun {
            outputs: self.dependency_outputs(emitter, &task.id)?,
            operator_context: Some(context),
        })
    }

    /// Drop the previous session and results for a from-scratch attempt.
    ///
    /// The compare mark always goes: its `fix_rounds` is the per-attempt fix
    /// Refresh stale nodes whose inputs are ready. A stale dependency selected
    /// by this sweep can finish first while unrelated branches keep running.
    pub async fn rerun_stale(&self, emitter: &Emitter) {
        self.rerun_stale_at_epoch(emitter, self.epoch()).await;
    }

    pub(crate) async fn rerun_stale_at_epoch(&self, emitter: &Emitter, epoch: u64) {
        let initial = emitter.persistence_snapshot();
        let mut pending = std::collections::BTreeSet::new();
        for (id, n) in &initial.nodes {
            if n.status == TaskStatus::Stale {
                pending.insert(id.clone());
                // Refreshing this node can invalidate descendants that
                // still have completed output when the sweep begins.
                pending.extend(downstream_ids(&initial, id));
            }
        }
        let mut dispatched = std::collections::HashSet::new();
        let mut workers = tokio::task::JoinSet::new();
        loop {
            let mut progressed = false;
            for id in pending.clone() {
                let claim = {
                    let _admission = self.admission.lock().expect("admission lock");
                    if self.epoch() != epoch {
                        pending.clear();
                        break;
                    }
                    let snap = emitter.persistence_snapshot();
                    if snap.nodes.get(&id).is_some_and(|n| {
                        n.depends_on.iter().any(|dep| {
                            pending.contains(dep)
                                || (dispatched.contains(dep)
                                    && snap.nodes.get(dep).is_some_and(|p| p.status.is_active()))
                        })
                    }) {
                        continue;
                    }
                    pending.remove(&id);
                    progressed = true;
                    if snap
                        .nodes
                        .get(&id)
                        .is_none_or(|n| n.status != TaskStatus::Stale)
                    {
                        continue;
                    }
                    let allow_missing = self
                        .task(&id)
                        .map(|task| task.allow_missing)
                        .unwrap_or_default();
                    if let Err(e) =
                        claim_node_with_missing(emitter, &id, NodeAction::Rerun, &allow_missing)
                    {
                        let message = format!("rerun-stale held back: {e}");
                        let _ = emitter.mutate_node_detail(&id, |node| {
                            node.replace_stderr(message);
                        });
                        continue;
                    }
                    dispatched.insert(id.clone());
                    NodeClaim { id, epoch }
                };
                let (tracked, emitter) = (self.clone(), emitter.clone());
                workers.spawn(async move { tracked.rerun_claimed(&emitter, claim).await });
            }
            if progressed {
                continue;
            }
            match workers.join_next().await {
                Some(Ok(Ok(()))) => {}
                Some(Ok(Err(e))) => eprintln!("stale rerun failed: {e:#}"),
                Some(Err(e)) => eprintln!("stale rerun driver died: {e}"),
                None => break,
            }
        }
    }

    pub(super) fn mark_downstream_stale(&self, emitter: &Emitter, id: &str) {
        let allow_missing_by_node = self.allow_missing_by_node();
        let repaired =
            emitter.mutate_control(|st| stale_descendants(st, id, true, &allow_missing_by_node));
        self.launch_repaired_pending(emitter, repaired);
    }

    fn allow_missing_by_node(&self) -> HashMap<String, Vec<String>> {
        self.tasks()
            .into_iter()
            .filter(|task| !task.allow_missing.is_empty())
            .map(|task| (task.id, task.allow_missing))
            .collect()
    }

    /// Start scheduler workers for skipped nodes whose blockers were repaired.
    /// Their original workers exited when they first settled `Skipped`, so the
    /// state transition alone would leave them Pending forever.
    fn launch_repaired_pending(&self, emitter: &Emitter, ids: Vec<String>) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        for id in ids {
            let tracked = self.clone();
            let emitter = emitter.clone();
            handle.spawn(async move { tracked.launch(&emitter, &id).await });
        }
    }

    /// Own the claim through error recovery and publish the terminal state
    /// once. The inner worker may yield for capacity, supervision or answers.
    async fn drive(
        &self,
        emitter: &Emitter,
        claim: NodeClaim,
        task: Task,
        mode: ExecMode,
        refresh: bool,
    ) -> Result<()> {
        if self.death_handlers {
            install_death_handlers();
        }
        let (tracked, emitter) = (self.clone(), emitter.clone());
        // The worker owns finalization even if the caller stops awaiting
        // this drive. A panic in execution still releases the claim.
        tokio::spawn(async move {
            let result =
                std::panic::AssertUnwindSafe(tracked.exec(&emitter, &task, mode, claim.epoch))
                    .catch_unwind()
                    .await
                    .unwrap_or_else(|_| Err(anyhow!("task worker panicked")));
            match result {
                Ok(status) => {
                    let failover_action = (status == TaskStatus::Waiting)
                        .then(|| tracked.pending_failover_action(&emitter, &claim.id))
                        .flatten();
                    if let Some(action_id) = failover_action {
                        if tracked.failover_auto_enabled(&task) {
                            match tracked.approve_failover_action(
                                &emitter,
                                &action_id,
                                None,
                                None,
                            ) {
                                Ok(launch) => {
                                    let continuation = tracked.clone();
                                    let continuation_emitter = emitter.clone();
                                    let node = claim.id.clone();
                                    tokio::spawn(async move {
                                        if let Err(error) = continuation
                                            .continue_claimed(
                                                &continuation_emitter,
                                                launch.claim,
                                                launch.prior,
                                            )
                                            .await
                                        {
                                            eprintln!(
                                                "warning: automatic failover continuation for '{node}' ended early: {error:#}"
                                            );
                                        }
                                    });
                                }
                                Err(error) => {
                                    let resolution = format!("automatic failover failed: {error}");
                                    if let Some((node, _)) = super::failover::settle_failover_decision_locked(
                                        &tracked,
                                        &emitter,
                                        &action_id,
                                        &resolution,
                                        "failover-unavailable",
                                        TaskStatus::Failed,
                                        crate::state::PendingActionStatus::Rejected,
                                    ) {
                                        tracked.disarm(&node);
                                    }
                                }
                            }
                        }
                        Ok(())
                    } else {
                        tracked.finish_node(&emitter, &claim, status, None, refresh);
                        Ok(())
                    }
                }
                Err(e) => {
                    tracked.finish_node(&emitter, &claim, TaskStatus::Failed, Some(&e), false);
                    Err(e)
                }
            }
        })
        .await
        .context("task driver died")?
    }

    pub(super) fn finish_node(
        &self,
        emitter: &Emitter,
        claim: &NodeClaim,
        status: TaskStatus,
        error: Option<&anyhow::Error>,
        refresh: bool,
    ) {
        let allow_missing_by_node = self.allow_missing_by_node();
        let mut repaired_pending = Vec::new();
        let detail = {
            let _admission = self.admission.lock().expect("admission lock");
            self.disarm(&claim.id);
            let mutation = emitter.mutate_node_detail_with_state(
                &claim.id,
                |n| {
                    n.status = status;
                    n.ask = None;
                    for q in &mut n.questions {
                        q.closed = true;
                    }
                    if let Some(error) = error {
                        let workspace_fallback = n
                            .metrics
                            .as_ref()
                            .and_then(|metrics| metrics.workspace_fallback.clone());
                        n.replace_stderr(paths::workspace_stderr(
                            format!("driver error: {error:#}"),
                            workspace_fallback.as_deref(),
                        ));
                        let failure = self
                            .task(&claim.id)
                            .map(|task| {
                                crate::watchdog::classify_driver_failure(
                                    &task.harness,
                                    task.model.as_deref(),
                                    error,
                                )
                            })
                            .or_else(|| {
                                Some(crate::watchdog::classify_driver_failure(
                                    &n.harness,
                                    n.model.as_deref(),
                                    error,
                                ))
                            });
                        let metrics = n.metrics_mut();
                        metrics.verdict = Some(core::workspace_error_verdict(error).into());
                        metrics.last_failure = failure;
                    } else if status == TaskStatus::Stopped {
                        // Name the real cause — an operator stop or a supervisor
                        // shutdown — and keep whatever the child already printed.
                        let reason = self.stop_reason();
                        if n.stderr.is_empty() {
                            n.replace_stderr(reason);
                        } else if !n.stderr.starts_with(reason) {
                            n.replace_stderr(format!("{reason}\n{}", n.stderr));
                        }
                    }
                    match status {
                        TaskStatus::Skipped => "(a dependency did not complete)".into(),
                        TaskStatus::Failed | TaskStatus::Stopped => first_line(&n.stderr),
                        _ => first_line(&n.output),
                    }
                },
                |st| {
                    if refresh || status == TaskStatus::Done {
                        repaired_pending = stale_descendants(
                            st,
                            &claim.id,
                            status == TaskStatus::Done,
                            &allow_missing_by_node,
                        );
                    }
                },
            );
            match mutation {
                Ok(Some(detail)) => detail,
                Ok(None) => panic!("claimed node missing during finish"),
                Err(e) => {
                    // Control recovery must not remain active merely because a
                    // terminal detail journal is temporarily unreadable. Settle
                    // scheduling metadata without inventing replacement detail;
                    // the original journal reference stays intact for retry.
                    eprintln!(
                        "warning: finishing '{}' without detail mutation: {e}",
                        claim.id
                    );
                    emitter.mutate_control(|st| {
                        if let Some(n) = st.nodes.get_mut(&claim.id) {
                            n.status = status;
                            n.ask = None;
                            for q in &mut n.questions {
                                q.closed = true;
                            }
                        }
                        if refresh || status == TaskStatus::Done {
                            repaired_pending = stale_descendants(
                                st,
                                &claim.id,
                                status == TaskStatus::Done,
                                &allow_missing_by_node,
                            );
                        }
                    });
                    format!("detail journal unavailable: {e}")
                }
            }
        };
        self.launch_repaired_pending(emitter, repaired_pending);
        if status == TaskStatus::Done {
            if let Some(task) = self
                .task(&claim.id)
                .filter(|t| t.view.as_deref() == Some("derby"))
            {
                let scan_ids = self.derby_scan_ids(&task);
                match emitter.try_snapshot_hydrating(scan_ids.iter().map(String::as_str)) {
                    Ok(snap) => {
                        crate::derby::build_report(
                            &snap.run_id,
                            &task.id,
                            &task,
                            &self.flow,
                            &snap,
                            self.art.dirs.root(),
                            &self.derby_arm_tasks(&task),
                            now_secs(),
                        );
                    }
                    Err(e) => {
                        eprintln!("warning: skipping derby report for '{}': {e:#}", task.id);
                    }
                }
            }
        }
        emitter.emit(RunEvent::Finished(&claim.id, status, &detail));
    }

    fn record_no_execution(
        &self,
        emitter: &Emitter,
        task: &Task,
        status: TaskStatus,
        reason: &str,
    ) {
        core::record_no_execution(&self.art, emitter, task, status, reason);
    }

    /// Execute one node, supervised: after every attempt the watchdog
    /// ([`crate::watchdog`]) inspects the result and may continue the same
    /// session (a nudge for a clipped/empty reply), answer a question
    /// (canned, in unattended mode) or park it for the operator, re-run the
    /// node from scratch (a failed attempt), or accept it. Every automated
    /// step is recorded as a `system` turn, and each attempt lands in its own
    /// artifact dir (`r0`, `r1`, … for fresh attempts, `t<secs>` for resumes).
    ///
    /// Supervision applies to first runs (and reruns) only: a human steer
    /// (`ExecMode::Resume` on entry) that fails stays visible as a failure —
    /// the human is right there to decide. Driver-level errors (bad argv,
    /// unresolvable prompt) are deterministic and propagate unchanged.
    ///
    /// Every entry is gated on the operator's stop flags and on supervisor
    /// shutdown: `epoch` identifies the drive the attempt belongs to (a stale
    /// run-stop denies it), shutdown denies unconditionally, and a node-stop
    /// planted while `Pending` does the same — the node settles `Stopped`
    /// without ever spawning. The admitted flag is retired on the way out so
    /// a later rerun starts clean.
    async fn exec(
        &self,
        emitter: &Emitter,
        task: &Task,
        mode: ExecMode,
        epoch: u64,
    ) -> Result<TaskStatus> {
        let Some(stop) = self.admit(&task.id, epoch) else {
            let reason = self.stopped_before_execution();
            self.record_no_execution(emitter, task, TaskStatus::Stopped, &reason);
            return Ok(TaskStatus::Stopped);
        };
        self.exec_inner(emitter, task, mode, &stop).await
    }

    /// The supervised attempt loop once admitted: the operator's stop flag
    /// selects inside every child wait and answer park, a `Stopped` verdict
    /// ends the loop without retry, and a stop that lands between attempts
    /// breaks at the top rather than spawning one more.
    async fn exec_inner(
        &self,
        emitter: &Emitter,
        task: &Task,
        mode: ExecMode,
        stop: &StopSet,
    ) -> Result<TaskStatus> {
        let conn = connector_for(&self.flow, task)?;
        // `echo` participates as the scripted test probe (its reply is the
        // rendered prompt / resume text, so the whole supervision loop is
        // exercisable in CI); the `prompt` block is data, not an agent.
        let manual = matches!(mode, ExecMode::Resume(..));
        if !conn.is_agent && conn.id != "echo" {
            let nonce = mode_nonce(&mode, 0);
            let (_, status, captured, _) = self
                .exec_once(emitter, task, &mode, &nonce, None, false, stop)
                .await?;
            return self.publish_result(task, status, captured).await;
        }
        let settings = supervision_settings(&self.flow, task, self.unattended);
        let mut nudges_left = if manual { 0 } else { settings.nudges };
        let mut retries_left = if manual { 0 } else { settings.retry };
        let mut auto_answers_left = crate::watchdog::AUTO_ANSWERS_MAX;
        // The transcript survives manual reruns and task edits. Only carry
        // operator input received during this particular watchdog drive.
        // compare/derby executions clear their transcript in reset_node, so
        // their pre-reset length is not a valid baseline for the new attempt.
        let transcript_reset = matches!(task.view.as_deref(), Some("compare") | Some("derby"))
            && matches!(
                mode,
                ExecMode::FirstRun { .. } | ExecMode::Continue { .. } | ExecMode::Handoff { .. }
            );
        let (first_question, mut first_turn) = {
            let snap = emitter.persistence_snapshot();
            let n = &snap.nodes[&task.id];
            (
                n.questions.len(),
                if transcript_reset { 0 } else { n.turns_count() },
            )
        };
        let mut attempt_no: u32 = 0;
        let handoff_base = match &mode {
            ExecMode::Handoff {
                outputs,
                operator_context,
                handoff_from,
            } => Some((
                outputs.clone(),
                operator_context.clone(),
                handoff_from.clone(),
            )),
            _ => None,
        };
        let mut mode = mode;
        let mut verdict_nudged = false;
        let mut continue_fallback_used = false;
        let mut last_failure_info = None;

        let (status, captured) = loop {
            emitter.set_status(&task.id, TaskStatus::Queued);
            let nonce = mode_nonce(&mode, attempt_no);
            let continue_initial =
                matches!(mode, ExecMode::Continue { .. }) && !continue_fallback_used;
            let executed = self
                .exec_once(emitter, task, &mode, &nonce, Some(&settings), !manual, stop)
                .await;
            let (verdict, status, captured, failure_info) = match executed {
                Ok(result) => result,
                Err(_error) if continue_initial => {
                    continue_fallback_used = true;
                    let source_node = match &mode {
                        ExecMode::Continue { source_node, .. } => source_node.clone(),
                        _ => String::new(),
                    };
                    emitter.append_turn(
                        &task.id,
                        Role::System,
                        format!(
                            "[zori] session resume from '{source_node}' failed — continuing in a fresh session with full review context"
                        ),
                    );
                    mode = self.continue_fallback_mode(emitter, task, &mode)?;
                    attempt_no += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if failure_info.is_some() {
                last_failure_info = failure_info.clone();
            }
            let snap = emitter.snapshot_hydrating([task.id.as_str()]);
            let n = &snap.nodes[&task.id];

            // A stop that landed during or just after this attempt (for
            // instance while output was draining) ends the drive without
            // another turn. A verdict the child already earned stands — it
            // exited on its own before the stop — while anything unfinished
            // (a parked question) settles `Stopped` through `finish_node`.
            if stop.is_fired() {
                break (
                    if status.is_terminal() {
                        status
                    } else {
                        TaskStatus::Stopped
                    },
                    captured,
                );
            }
            // A failed summary must never replay the original task. The last
            // attempt and its partial output are already in the manifest.
            if matches!(mode, ExecMode::CoddySummary { .. }) && verdict != Verdict::Ok {
                break (status, captured);
            }
            // A continued session can fail before producing a usable reply
            // (notably cwd-bound CLI session stores). Do not spend watchdog
            // retries on the broken resume: switch exactly once to a fresh,
            // self-contained brief that carries the previous iteration plus
            // the review findings.
            if continue_initial
                && (status == TaskStatus::Failed || matches!(verdict, Verdict::Retry(_)))
            {
                continue_fallback_used = true;
                let source_node = match &mode {
                    ExecMode::Continue { source_node, .. } => source_node.clone(),
                    _ => String::new(),
                };
                emitter.append_turn(
                    &task.id,
                    Role::System,
                    format!(
                        "[zori] session resume from '{source_node}' failed — continuing in a fresh session with full review context"
                    ),
                );
                mode = self.continue_fallback_mode(emitter, task, &mode)?;
                attempt_no += 1;
                continue;
            }
            if !manual {
                if let (Verdict::Retry(reason), Some(failure)) = (&verdict, &failure_info) {
                    if !failure.class.allows_same_pair_retry() {
                        Self::watchdog_note(
                            emitter,
                            &task.id,
                            format!(
                                "[watchdog] attempt failed ({reason}); class {} is not retryable on the same harness/model",
                                failure.class.as_str()
                            ),
                        );
                    }
                }
            }
            match verdict {
                // The process stop verdict ends the drive without another turn.
                Verdict::Stopped => break (TaskStatus::Stopped, captured),
                Verdict::CoddyStepLimit(steps) => {
                    let Some(SessionRef::Coddy {
                        sessions_dir,
                        session_id,
                    }) = n.session.clone()
                    else {
                        break (status, captured);
                    };
                    if nudges_left == 0 {
                        break (status, captured);
                    }
                    nudges_left -= 1;
                    Self::count_nudge(emitter, &task.id);
                    Self::watchdog_note(emitter, &task.id, format!(
                        "[watchdog] Coddy hit its limit of {steps} steps. Requesting the final report in the same session."
                    ));
                    mode = ExecMode::CoddySummary {
                        sessions_dir,
                        session_id,
                    };
                    continue;
                }
                Verdict::Retry(reason)
                    if retries_left > 0
                        && failure_info
                            .as_ref()
                            .is_none_or(|failure| failure.class.allows_same_pair_retry()) =>
                {
                    retries_left -= 1;
                    attempt_no += 1;
                    let handoff = handoff_base.is_some();
                    Self::watchdog_note(
                        emitter,
                        &task.id,
                        if handoff {
                            format!("[watchdog] attempt failed ({reason}) — retrying the continuation in the same workspace, {retries_left} retries left")
                        } else {
                            format!("[watchdog] attempt failed ({reason}) — restarting from scratch, {retries_left} retries left")
                        },
                    );
                    // A fresh retry is rebuilt from the task's own upstream
                    // outputs, but keeps what the operator said during this
                    // drive so the correction is not lost (`exec_once` resets
                    // the node for every fresh execution). Handoff retries are
                    // different: their whole purpose is workspace/context
                    // preservation, so they must not degenerate into a
                    // workspace-resetting FirstRun and lose the handoff brief.
                    // compare/derby fresh executions clear their transcript in
                    // reset_node. The baseline captured before the first attempt
                    // can then be larger than the new history; treat that as a
                    // reset and count turns from the new transcript's start
                    // instead of slicing out of bounds.
                    if n.turns.len() < first_turn {
                        first_turn = 0;
                    }
                    let operator_context = Self::operator_context(
                        &n.questions[first_question..],
                        &n.turns[first_turn..],
                    );
                    mode = match &handoff_base {
                        Some((outputs, base_context, handoff_from)) => {
                            // The first handoff brief points at the attempt
                            // that preceded the continuation. A watchdog retry
                            // must additionally transfer the continuation
                            // attempt that just failed: the workspace is shared,
                            // but its stdout/stderr would otherwise be erased by
                            // the next fresh execution.
                            let mut evidence = String::new();
                            if !n.output.trim().is_empty() || !n.stderr.trim().is_empty() {
                                evidence.push_str(
                                    "## Immediately preceding continuation attempt\nThis retry follows another continuation attempt that failed in the same workspace. Preserve its useful work; do not treat the workspace as belonging only to the older run.\n\n",
                                );
                                if let Some((nonce, dir)) = self.latest_attempt_dir(&task.id) {
                                    let _ = std::fmt::Write::write_fmt(
                                        &mut evidence,
                                        format_args!(
                                            "Attempt `{nonce}` artifacts: `{}`\n\n",
                                            dir.display()
                                        ),
                                    );
                                }
                                if !n.output.trim().is_empty() {
                                    evidence.push_str("### Partial output before the failure\n");
                                    evidence.push_str(&tail_text(n.output.trim(), 8_000));
                                    evidence.push_str("\n\n");
                                }
                                if !n.stderr.trim().is_empty() {
                                    evidence.push_str("### Diagnostics before the failure\n");
                                    evidence.push_str(&tail_text(n.stderr.trim(), 4_000));
                                    evidence.push('\n');
                                }
                            }
                            let merged = [
                                base_context.clone(),
                                (!evidence.is_empty()).then_some(evidence),
                                operator_context,
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join("\n\n");
                            ExecMode::Handoff {
                                outputs: outputs.clone(),
                                operator_context: (!merged.is_empty()).then_some(merged),
                                handoff_from: handoff_from.clone(),
                            }
                        }
                        _ => self.first_run(emitter, &task.id, operator_context)?,
                    };
                    continue;
                }
                Verdict::Ask(_)
                    if settings.unattended && auto_answers_left > 0 && resumable(&n.session) =>
                {
                    auto_answers_left -= 1;
                    Self::watchdog_note(
                        emitter,
                        &task.id,
                        format!(
                            "[watchdog] question in unattended mode, auto-answering ({auto_answers_left} auto-answers left):\n{}",
                            crate::watchdog::AUTO_ANSWER
                        ),
                    );
                    let sess = n.session.clone().expect("resumable checked");
                    mode = ExecMode::Resume(sess, crate::watchdog::AUTO_ANSWER.to_string());
                    continue;
                }
                Verdict::Ask(_) if status == TaskStatus::Waiting => {
                    let Some(answer) = self
                        .wait_for_answers(emitter, &task.id, settings.ask_timeout_secs, stop)
                        .await
                    else {
                        break (
                            if stop.is_fired() {
                                TaskStatus::Stopped
                            } else {
                                TaskStatus::Failed
                            },
                            captured,
                        );
                    };
                    // The answer is a fresh planner turn too, so it reasons from
                    // the board the operator holds now (`answer_question` stored
                    // it before we wake here). Empty for a plain node that never
                    // sent a canvas, so this is a no-op off the chat path.
                    let prompt = format!("{answer}{}", self.graph_context());
                    mode = ExecMode::Resume(n.session.clone().expect("resumable checked"), prompt);
                    continue;
                }
                Verdict::Nudge(kind) if nudges_left > 0 && resumable(&n.session) => {
                    nudges_left -= 1;
                    Self::count_nudge(emitter, &task.id);
                    Self::watchdog_note(
                        emitter,
                        &task.id,
                        format!(
                            "[watchdog] the reply looks unfinished, nudging ({nudges_left} nudges left):\n{}",
                            crate::watchdog::nudge_text(kind)
                        ),
                    );
                    let sess = n.session.clone().expect("resumable checked");
                    mode = ExecMode::Resume(sess, crate::watchdog::nudge_text(kind).to_string());
                    continue;
                }
                // Terminal: the agent's last reply is final. For a supermodel
                // chat node this is where a ` ```zori-flow ` block becomes a
                // server-checked proposal — and, if invalid, earns one bounded
                // repair turn. A compare node gets the same bounded repair
                // opportunity for its machine-readable block. For every other
                // node both gates are no-ops.
                _ => {
                    if let Some(fix) = self.proposal_gate(emitter, task).await {
                        Self::count_nudge(emitter, &task.id);
                        mode = fix;
                        continue;
                    }
                    if let Some(fix) = self.compare_gate(emitter, task).await? {
                        Self::count_nudge(emitter, &task.id);
                        mode = fix;
                        continue;
                    }
                    if let Some(fix) = self.derby_gate(emitter, task).await? {
                        Self::count_nudge(emitter, &task.id);
                        mode = fix;
                        continue;
                    }
                    match self.review_gate(emitter, task, status, verdict_nudged) {
                        super::orchestration::ReviewGate::Nudge(fix) => {
                            verdict_nudged = true;
                            Self::count_nudge(emitter, &task.id);
                            mode = fix;
                            continue;
                        }
                        super::orchestration::ReviewGate::Escalated
                        | super::orchestration::ReviewGate::None => {}
                    }
                    break (status, captured);
                }
            }
        };
        if status == TaskStatus::Failed && !manual {
            if let Some(failure) = last_failure_info.as_ref() {
                if self.park_failover(
                    emitter,
                    task,
                    failure,
                    settings.ask_timeout_secs,
                    settings.unattended,
                )? {
                    return Ok(TaskStatus::Waiting);
                }
            }
        }
        self.publish_result(task, status, captured).await
    }

    async fn publish_result(
        &self,
        task: &Task,
        status: TaskStatus,
        captured: Option<paths::Captured>,
    ) -> Result<TaskStatus> {
        if let (TaskStatus::Done, Some(captured)) = (status, captured) {
            captured.publish(self.art.dirs.task_dir(&task.id)).await?;
        }
        Ok(status)
    }

    fn count_nudge(emitter: &Emitter, id: &str) {
        emitter.mutate_control(|st| {
            let metrics = st.nodes.get_mut(id).expect("executing node").metrics_mut();
            metrics.nudges = metrics.nudges.saturating_add(1);
        });
    }

    /// Preserve operator turns in the order they arrived. Answers also appear
    /// as human turns, so annotate them with their question in place.
    fn operator_context(
        questions: &[crate::state::OperatorQuestion],
        turns: &[crate::state::Turn],
    ) -> Option<String> {
        let mut answered: Vec<_> = questions.iter().filter(|q| q.answer.is_some()).collect();
        let mut entries = Vec::new();
        for turn in turns.iter().filter(|t| t.role == Role::Human) {
            let text = turn.text.trim();
            if text.is_empty() {
                continue;
            }
            let entry = if let Some(i) = answered
                .iter()
                .position(|q| q.answer.as_deref().map(str::trim) == Some(text))
            {
                let q = answered.remove(i);
                format!(
                    "Earlier the task asked:\n{}\n\nThe operator answered:\n{text}",
                    q.text
                )
            } else {
                format!("Operator clarification:\n{text}")
            };
            entries.push(entry);
        }
        // compare/derby reset the transcript on every fresh attempt, so from
        // the second watchdog retry on, the human turn carrying an ASK answer
        // is gone even though the answer itself survives in `questions`.
        // Reconstruct those exchanges; unanswered-before clarifications that
        // only ever lived in the transcript are unrecoverable by design, but
        // an explicit question/answer pair must never be silently dropped.
        // The reconstructed entries belong BEFORE the surviving turn entries:
        // their human turns were erased by a reset, so every one of them
        // predates the last reset, while every surviving human turn postdates
        // it — and `questions` itself is ordered chronologically. Appending
        // them after the turns would let an outdated answer override its own
        // correction in the rebuilt prompt.
        let mut reconstructed = Vec::new();
        for q in answered {
            let answer = q.answer.as_deref().expect("filtered answered").trim();
            if answer.is_empty() {
                continue;
            }
            reconstructed.push(format!(
                "Earlier the task asked:\n{}\n\nThe operator answered:\n{answer}",
                q.text
            ));
        }
        reconstructed.append(&mut entries);
        entries = reconstructed;
        (!entries.is_empty()).then(|| format!(
            "# Operator clarifications from the interrupted attempt\n\
             Treat these operator statements as authoritative corrections and incorporate them into the fresh attempt.\n\n{}",
            entries.join("\n\n")
        ))
    }

    fn watchdog_note(emitter: &Emitter, id: &str, text: String) {
        emitter.emit(RunEvent::Watchdog(id, &text));
        emitter.append_turn(id, Role::System, text);
        emitter.mutate_control(|st| {
            if let Some(n) = st.nodes.get_mut(id) {
                n.nudges.push(now_secs())
            }
        });
    }

    /// The propose→validate→(fix) gate, run once when a chat node's turn is
    /// final. Reads the model's committed reply, and if it carried a
    /// ` ```zori-flow ` block, validates it with the *same* validator the flow
    /// builder uses and stores the verdict on the node as a [`FlowProposal`].
    /// A valid graph is parked for the operator's Run click; an invalid one
    /// earns a single bounded continuation turn (the [`crate::proposal`]
    /// `fix_instruction`) so the model can repair it before giving up. Returns
    /// the `Resume` to take for a repair turn, or `None` to end the turn.
    ///
    /// A no-op for every non-chat node (`is_chat` false → break unchanged), so
    /// it cannot perturb ordinary flow supervision.
    pub(super) async fn proposal_gate(&self, emitter: &Emitter, task: &Task) -> Option<ExecMode> {
        // Only a supermodel dialogue proposes graphs; a normal flow has nothing
        // to gate here, and a node that never ran (no snapshot) has no reply.
        let snap = emitter.snapshot_hydrating([task.id.as_str()]);
        if !snap.is_chat {
            return None;
        }
        let node = snap.nodes.get(&task.id)?;
        // No block in this reply is a plain conversational turn (phase 1 of the
        // protocol: the model thinks and asks) — keep any prior proposal and end.
        // Review M12: the parse + full builder validation run on a blocking
        // thread, not this runtime worker (an oversized/hostile graph YAML
        // would otherwise stall every other run's event handling), and an
        // oversized block surfaces as an invalid proposal, not silence.
        let proposal = crate::proposal::from_reply_async(node.output.clone()).await?;
        let turn = node
            .turns
            .iter()
            .rposition(|t| t.role == Role::Agent && t.text == node.output);
        let prior_fix = node.proposal.as_ref().map(|p| p.fix_rounds).unwrap_or(0);
        let resumable_here = resumable(&node.session);
        let session = node.session.clone();
        // The three-way-merge base the console needs: what both sides last
        // agreed on. Prefer the agent's last accepted graph (the previous
        // valid proposal's spec) — the operator's edits made after it was
        // placed, before sending this turn or during the reply, then read as
        // operator-owned, so a reply echoing pre-edit values cannot revert
        // them. Without an earlier accepted proposal the board shipped with
        // this turn is the only common view (there is nothing to protect
        // against: the agent has never spoken in graphs).
        let base = node
            .proposal
            .as_ref()
            .and_then(|p| p.spec.clone())
            .or_else(|| self.canvas.lock().expect("canvas lock").clone());

        if proposal.valid {
            emitter.mutate_control(move |st| {
                if let Some(n) = st.nodes.get_mut(&task.id) {
                    n.proposal = Some(FlowProposal {
                        raw: proposal.raw,
                        hash: proposal.hash,
                        valid: true,
                        errors: Vec::new(),
                        warnings: proposal.warnings,
                        levels: proposal.levels,
                        spec: proposal.spec,
                        preview: proposal.preview,
                        turn,
                        base,
                        placed_at: None,
                        fix_rounds: prior_fix,
                        status: ProposalStatus::Proposed,
                        run_id: None,
                        ts: now_secs(),
                    });
                }
            });
            return None;
        }

        // Invalid. Ask the model to repair it — but bounded, so a looping model
        // cannot spin the run the way watchdog nudges are bounded.
        let repair = prior_fix < crate::proposal::MAX_FIX_ROUNDS && resumable_here;
        // Compute the repair text while `proposal.errors` is still ours; the
        // store closure below moves `proposal` into itself.
        let fix_text = repair.then(|| crate::proposal::fix_instruction(&proposal.errors));
        if repair {
            emitter.append_turn(
                &task.id,
                Role::System,
                format!(
                    "[zori] the proposal failed validation — asking the model to fix it (round {}/{})",
                    prior_fix + 1,
                    crate::proposal::MAX_FIX_ROUNDS
                ),
            );
        }
        let task_id = task.id.clone();
        let store = move |st: &mut crate::state::RunState| {
            if let Some(n) = st.nodes.get_mut(&task_id) {
                n.proposal = Some(FlowProposal {
                    raw: proposal.raw,
                    hash: proposal.hash,
                    valid: false,
                    errors: proposal.errors,
                    warnings: Vec::new(),
                    levels: Vec::new(),
                    spec: None,
                    preview: proposal.preview,
                    turn,
                    base: None,
                    placed_at: None,
                    fix_rounds: if repair { prior_fix + 1 } else { prior_fix },
                    status: ProposalStatus::Proposed,
                    run_id: None,
                    ts: now_secs(),
                });
            }
        };
        emitter.mutate_control(store);
        if let Some(text) = fix_text {
            return Some(ExecMode::Resume(session.expect("resumable checked"), text));
        }
        None
    }

    /// The compare gate, run when a `view: compare` node's turn is final.
    /// It validates the newest agent reply's `zori-compare` block and anchors
    /// its quotes against the current source outputs. A correct block ends the
    /// drive; a missing/invalid block or unanchored quotes earn a bounded
    /// same-session repair turn. The node never fails because of its block —
    /// when the budget or session is gone, the report simply remains partial
    /// or invalid.
    pub(super) async fn compare_gate(
        &self,
        emitter: &Emitter,
        task: &Task,
    ) -> Result<Option<ExecMode>> {
        if task.view.as_deref() != Some("compare") {
            return Ok(None);
        }
        let scan_ids = Self::detail_scan_ids(task);
        let snap = emitter.try_snapshot_hydrating(scan_ids.iter().map(String::as_str))?;
        let Some(node) = snap.nodes.get(&task.id) else {
            return Ok(None);
        };
        let Some((turn_index, turn)) = node
            .turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, turn)| turn.role == Role::Agent)
        else {
            return Ok(None);
        };

        let extraction = crate::compare::extract(&turn.text);
        if extraction.is_none()
            && node
                .turns
                .iter()
                .take(turn_index)
                .any(|t| t.role == Role::Agent && crate::compare::extract(&t.text).is_some())
        {
            // A conversational answer after a block-bearing turn is normal:
            // the report stays anchored to the newest block, and the operator's
            // question does not count as a regression.
            return Ok(None);
        }

        let expected = crate::compare::source_ids(&task.depends_on, &snap);
        let mut unanchored = Vec::new();
        let request;
        let mut mark_state = crate::compare::CompareState::Missing;
        match extraction {
            None => {
                request = crate::compare::FixRequest::NoBlock;
            }
            Some(ex) => match crate::compare::parse(ex.block, &expected) {
                Ok(block) => {
                    for idea in &block.ideas {
                        for (source, text) in &idea.quotes {
                            let output = snap
                                .nodes
                                .get(source)
                                .map(|n| n.output.as_str())
                                .unwrap_or("");
                            if crate::compare::anchor(text, output).match_kind
                                == crate::compare::AnchorMatch::None
                            {
                                let found_in = expected
                                    .iter()
                                    .filter(|other| *other != source)
                                    .filter(|other| {
                                        let other_output = snap
                                            .nodes
                                            .get(*other)
                                            .map(|n| n.output.as_str())
                                            .unwrap_or("");
                                        matches!(
                                            crate::compare::anchor(text, other_output).match_kind,
                                            crate::compare::AnchorMatch::Exact
                                                | crate::compare::AnchorMatch::Normalized
                                        )
                                    })
                                    .cloned()
                                    .collect();
                                unanchored.push(crate::compare::BadQuote {
                                    idea: idea.id.clone(),
                                    title: idea.title.clone(),
                                    source: source.clone(),
                                    text: text.clone(),
                                    found_in,
                                });
                            }
                        }
                    }
                    mark_state = if unanchored.is_empty() {
                        crate::compare::CompareState::Ok
                    } else {
                        crate::compare::CompareState::Partial
                    };
                    request = if unanchored.is_empty() {
                        crate::compare::FixRequest::Quotes(Vec::new())
                    } else {
                        crate::compare::FixRequest::Quotes(unanchored.clone())
                    };
                }
                Err(errors) => {
                    mark_state = crate::compare::CompareState::Invalid;
                    request = crate::compare::FixRequest::Errors(errors);
                }
            },
        }

        let prior_fix = node
            .compare
            .as_ref()
            .map(|mark| mark.fix_rounds)
            .unwrap_or(0);
        let resumable_here = resumable(&node.session);
        let session = node.session.clone();
        let issue_count = match &request {
            crate::compare::FixRequest::NoBlock => 1,
            crate::compare::FixRequest::Errors(errors) => errors.len(),
            crate::compare::FixRequest::Quotes(quotes) => quotes.len(),
        };
        if issue_count == 0 {
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(&task.id) {
                    n.compare = Some(crate::state::CompareMark {
                        fix_rounds: prior_fix,
                        turn: turn_index,
                        unanchored: 0,
                        state: mark_state.as_str().to_string(),
                    });
                }
            });
            return Ok(None);
        }

        let repair = prior_fix < crate::compare::MAX_COMPARE_FIXES && resumable_here;
        let fix_rounds = if repair { prior_fix + 1 } else { prior_fix };
        let fix_text = repair.then(|| crate::compare::fix_instruction(&request));
        if repair {
            emitter.append_turn(
                &task.id,
                Role::System,
                format!(
                    "[zori] compare block needs fixing — {} quotes not found (round {}/{})",
                    issue_count,
                    fix_rounds,
                    crate::compare::MAX_COMPARE_FIXES
                ),
            );
        }
        emitter.mutate_control(|st| {
            if let Some(n) = st.nodes.get_mut(&task.id) {
                n.compare = Some(crate::state::CompareMark {
                    fix_rounds,
                    turn: turn_index,
                    unanchored: unanchored.len() as u32,
                    state: mark_state.as_str().to_string(),
                });
            }
        });
        if let Some(text) = fix_text {
            return Ok(Some(ExecMode::Resume(
                session.expect("resumable checked"),
                text,
            )));
        }
        Ok(None)
    }

    /// Validate and anchor the newest `zori-derby` block, then spend at most
    /// two same-session repair turns on missing, invalid or unanchored evidence.
    /// The node's success/failure remains the agent harness's result; a bad
    /// machine-readable block never fails the node.
    pub(super) async fn derby_gate(
        &self,
        emitter: &Emitter,
        task: &Task,
    ) -> Result<Option<ExecMode>> {
        if task.view.as_deref() != Some("derby") {
            return Ok(None);
        }
        let scan_ids = self.derby_scan_ids(task);
        let snap = emitter.try_snapshot_hydrating(scan_ids.iter().map(String::as_str))?;
        let Some(node) = snap.nodes.get(&task.id) else {
            return Ok(None);
        };
        let Some((turn_index, turn)) = node
            .turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, turn)| turn.role == Role::Agent)
        else {
            return Ok(None);
        };

        let extraction = crate::derby::extract(&turn.text);
        if extraction.is_none()
            && node
                .turns
                .iter()
                .take(turn_index)
                .any(|t| t.role == Role::Agent && crate::derby::extract(&t.text).is_some())
        {
            return Ok(None);
        }

        let run_root = self.art.dirs.root().to_path_buf();
        let arm_tasks = self.derby_arm_tasks(task);
        let computed = crate::derby::task_blinding(&snap.run_id, task);
        let blind = node
            .derby
            .as_ref()
            .filter(|mark| !mark.blinding.is_empty())
            .map(|mark| mark.blinding.clone())
            .unwrap_or_else(|| computed.clone());
        let dossier_path = self.art.dirs.task_dir(&task.id).join("derby-dossier.json");
        let dossier = std::fs::read_to_string(&dossier_path)
            .ok()
            .and_then(|text| serde_json::from_str::<crate::derby::Dossier>(&text).ok())
            .filter(|cached| cached.blinding == blind)
            .unwrap_or_else(|| {
                let (arms, patches) = if task.run_arm_ids().is_empty() {
                    crate::derby::gather_arms(
                        &run_root,
                        &snap,
                        task,
                        &self.flow,
                        &arm_tasks,
                        &blind,
                        now_secs(),
                    )
                } else {
                    crate::derby::gather_run_arms(&run_root, task, &blind, now_secs())
                };
                let overlap = crate::derby::overlap(&arms);
                let conditions = crate::derby::condition_groups(&arms);
                let kind = crate::derby::dossier_kind(task, &arms);
                crate::derby::Dossier {
                    arms,
                    patches,
                    overlap,
                    rubric: crate::derby::effective_rubric(task.in_text(), kind),
                    blinding: blind.clone(),
                    check: crate::derby::ReportCheck {
                        command: task.check.clone(),
                        timeout_secs: crate::derby::DEFAULT_CHECK_SECS,
                        repeats: crate::derby::check_repeat_count(task),
                        ran: task.check.as_deref().is_some_and(|c| !c.trim().is_empty()),
                    },
                    conditions,
                    base: crate::derby::dossier_base(&run_root, task),
                    zori: env!("CARGO_PKG_VERSION").to_string(),
                    evidence: crate::derby::evidence_fingerprint(
                        &run_root, &snap, task, &arm_tasks,
                    ),
                }
            });

        let mut unanchored = Vec::new();
        let request;
        let mut mark_state = crate::compare::CompareState::Missing;
        match extraction {
            None => {
                request = crate::derby::FixRequest::NoBlock;
            }
            Some(ex) => match crate::derby::parse_dossier_block(ex.block, &dossier) {
                Ok(block) => {
                    let (_, _, bad) = crate::derby::resolve(&block, &dossier, &run_root);
                    mark_state = if bad.is_empty() {
                        crate::compare::CompareState::Ok
                    } else {
                        crate::compare::CompareState::Partial
                    };
                    unanchored = bad.clone();
                    request = if bad.is_empty() {
                        crate::derby::FixRequest::Anchors(Vec::new())
                    } else {
                        crate::derby::FixRequest::Anchors(bad)
                    };
                }
                Err(errors) => {
                    mark_state = crate::compare::CompareState::Invalid;
                    request = crate::derby::FixRequest::Errors(errors);
                }
            },
        }

        let prior_fix = node.derby.as_ref().map(|mark| mark.fix_rounds).unwrap_or(0);
        let resumable_here = resumable(&node.session);
        let session = node.session.clone();
        let issue_count = match &request {
            crate::derby::FixRequest::NoBlock => 1,
            crate::derby::FixRequest::Errors(errors) => errors.len(),
            crate::derby::FixRequest::Anchors(items) => items.len(),
        };
        if issue_count == 0 {
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(&task.id) {
                    n.derby = Some(crate::state::DerbyMark {
                        fix_rounds: prior_fix,
                        turn: turn_index,
                        unanchored: 0,
                        state: mark_state.as_str().to_string(),
                        blinding: blind.clone(),
                    });
                }
            });
            return Ok(None);
        }

        let repair = prior_fix < crate::derby::MAX_DERBY_FIXES && resumable_here;
        let fix_rounds = if repair { prior_fix + 1 } else { prior_fix };
        let fix_text = repair.then(|| crate::derby::fix_instruction(&request));
        if repair {
            emitter.append_turn(
                &task.id,
                Role::System,
                format!(
                    "[zori] derby block needs fixing — {} unresolved item(s) (round {}/{})",
                    issue_count,
                    fix_rounds,
                    crate::derby::MAX_DERBY_FIXES
                ),
            );
        }
        emitter.mutate_control(|st| {
            if let Some(n) = st.nodes.get_mut(&task.id) {
                n.derby = Some(crate::state::DerbyMark {
                    fix_rounds,
                    turn: turn_index,
                    unanchored: unanchored.len() as u32,
                    state: mark_state.as_str().to_string(),
                    blinding: blind.clone(),
                });
            }
        });
        if let Some(text) = fix_text {
            return Ok(Some(ExecMode::Resume(
                session.expect("resumable checked"),
                text,
            )));
        }
        Ok(None)
    }

    /// Render a derby first-run prompt: interpolate the operator text as usual,
    /// replace the standard `# <dependency>` sections with the deterministic
    /// blind dossier, then keep skills, output spec and protocol in their usual
    /// closing positions.
    fn render_derby_prompt(
        &self,
        task: &Task,
        outputs: &HashMap<String, String>,
        ctx: &PromptCtx,
        preamble: Option<&str>,
        skills: Option<&str>,
        dossier: &crate::derby::Dossier,
    ) -> Result<String> {
        let mut bare = task.clone();
        bare.depends_on.clear();
        bare.out = None;
        let mut s = render_prompt(&bare, &self.inputs, outputs, ctx, None, None)?;
        s.push_str(&crate::derby::prompt_sections(
            dossier,
            self.art.dirs.root(),
        ));
        if let Some(sk) = skills.map(str::trim).filter(|p| !p.is_empty()) {
            if !s.ends_with('\n') {
                s.push('\n');
            }
            s.push_str("\n\n");
            s.push_str(sk);
            s.push('\n');
        }
        if let Some(out) = task
            .out
            .as_ref()
            .map(|o| o.trim())
            .filter(|o| !o.is_empty())
        {
            if !s.ends_with('\n') {
                s.push('\n');
            }
            s.push_str("\n# Output\n");
            s.push_str(out);
            s.push('\n');
        }
        if let Some(pre) = preamble.map(str::trim).filter(|p| !p.is_empty()) {
            if !s.ends_with('\n') {
                s.push('\n');
            }
            s.push('\n');
            s.push_str(pre);
            s.push('\n');
        }
        Ok(s)
    }

    pub(crate) async fn wait_for_answers(
        &self,
        emitter: &Emitter,
        id: &str,
        timeout_secs: u64,
        stop: &StopSet,
    ) -> Option<String> {
        emitter.append_turn(
            id,
            Role::System,
            "[watchdog] waiting for the operator's answers",
        );
        let deadline = tokio::time::Instant::now().checked_add(Duration::from_secs(timeout_secs));
        loop {
            // notify_waiters wakes all registered nodes. Register before checking
            // the durable predicate so a reply cannot fall between check and wait.
            let notified = self.answers.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let mut response = None;
            let mut failed = false;
            let _ = emitter.mutate_node_detail(id, |n| {
                let mut timed_out = false;
                let open: Vec<usize> = n
                    .questions
                    .iter()
                    .enumerate()
                    .filter_map(|(index, q)| (!q.closed).then_some(index))
                    .collect();
                if let Some(&question_index) = open
                    .iter()
                    .find(|&&index| n.questions[index].answer.is_none())
                {
                    let question = n.questions[question_index].text.clone();
                    n.ask = Some(format!("ASK: {question}"));
                    let expired = timeout_secs > 0
                        && deadline.is_some_and(|d| tokio::time::Instant::now() >= d);
                    let stderr = if self.operator_input_closed.load(Ordering::Relaxed) {
                        "watchdog: operator input closed before an answer".into()
                    } else if expired {
                        timed_out = true;
                        format!("watchdog: operator answer timed out after {timeout_secs}s")
                    } else {
                        return;
                    };
                    n.replace_stderr(stderr);
                    failed = true;
                } else {
                    response = Some(if open.len() == 1 && !n.questions[open[0]].inline {
                        n.questions[open[0]].answer.clone().expect("answered")
                    } else {
                        open.iter()
                            .map(|&index| {
                                let q = &n.questions[index];
                                format!("{} — {}", q.text, q.answer.as_deref().unwrap())
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    });
                    n.status = TaskStatus::Queued;
                }
                for index in open {
                    n.questions[index].closed = true;
                }
                n.ask = None;
                if timed_out {
                    let metrics = n.metrics_mut();
                    metrics.timeouts = metrics.timeouts.saturating_add(1);
                }
            });
            if failed || response.is_some() {
                return response;
            }
            // The operator's stop unparks a Waiting node too — settled
            // `Stopped`, not `Failed`, and never reaching the deadline arm.
            let parked = async move {
                if let Some(d) = deadline.filter(|_| timeout_secs != 0) {
                    let _ = tokio::time::timeout_at(d, notified).await;
                } else {
                    notified.await;
                }
            };
            tokio::select! {
                _ = stop.fired() => {
                    return None;
                }
                _ = parked => {}
            }
        }
    }

    /// Legacy clients can answer a single parked question without its ID.
    pub async fn answer(&self, emitter: &Emitter, id: &str, text: &str) -> Result<()> {
        self.answer_question(emitter, id, None, text, None)
    }

    pub fn answer_question(
        &self,
        emitter: &Emitter,
        id: &str,
        question_id: Option<usize>,
        text: &str,
        graph: Option<serde_json::Value>,
    ) -> Result<()> {
        anyhow::ensure!(!text.trim().is_empty(), "empty answer");
        // Remember the board BEFORE waking the parked loop: its ASK-answer
        // resume reads `graph_context()` the instant `notify_waiters` lands, so
        // the canvas must already be stored. Same rule as `steer` — an absent
        // graph keeps the last known board rather than clearing it.
        self.set_canvas(graph);
        let accepted = {
            let _admission = self.lock_graph();
            anyhow::ensure!(
                self.pending_failover_action(emitter, id).is_none(),
                "node '{id}' is parked for failover — resolve the failover action instead of answering"
            );
            let mut accepted = false;
            let _ = emitter.mutate_node_detail(id, |n| {
                if !n.status.accepts_answers() {
                    return;
                }
                let status = n.status;
                let mut matching = n.questions.iter_mut().filter(|q| {
                    !q.closed
                        && q.answer.is_none()
                        && question_id.map_or(status == TaskStatus::Waiting, |qid| q.id == qid)
                });
                let Some(q) = matching.next() else { return };
                if matching.next().is_some() {
                    return;
                }
                q.answer = Some(text.to_owned());
                n.push_turn(Role::Human, text.to_owned());
                accepted = true;
            });
            accepted
        };
        anyhow::ensure!(
            accepted,
            "question is closed, already answered, or requires a question_id"
        );
        self.answers.notify_waiters();
        Ok(())
    }

    pub(crate) fn execution_core<'a>(&'a self, emitter: &'a Emitter) -> core::ExecutionCore<'a> {
        core::ExecutionCore::new(
            emitter,
            &self.art,
            self.flow.cwd.clone(),
            &self.sessions_dir,
            &self.permits,
            &self.answers,
            self.control.as_ref(),
            self.default_timeout,
            #[cfg(test)]
            self.pre_spawn_probe.clone(),
        )
    }

    /// Scopes for the child token. DAG orchestration rules stay in this
    /// adapter; the core only issues the claims it is given.
    fn pipeline_token_grant(&self, emitter: &Emitter, task: &Task) -> core::TokenGrant {
        let Some(ctrl) = &self.control else {
            return core::TokenGrant::default();
        };
        let snap = emitter.persistence_snapshot();
        let depth = snap.nodes.get(&task.id).map(|n| n.depth).unwrap_or(0);
        let orch = crate::config::ResolvedOrchestration::from_flow(&self.flow);
        let mut scopes = ctrl.scopes.clone();
        if orch.mode != crate::config::OrchestrationMode::Manual
            && !snap.is_chat
            && task.view.as_deref() != Some("derby")
        {
            if depth < orch.max_depth && !scopes.contains(&crate::control::AgentScope::Spawn) {
                scopes.push(crate::control::AgentScope::Spawn);
            }
            if !scopes.contains(&crate::control::AgentScope::Feedback) {
                scopes.push(crate::control::AgentScope::Feedback);
            }
        }
        core::TokenGrant {
            scopes,
            depth,
            invocation_id: None,
        }
    }

    /// Freeze or reuse the blind derby dossier for a judge attempt. This is
    /// DAG/Derby evidence assembly and therefore stays outside the core.
    async fn prepare_derby_dossier(
        &self,
        emitter: &Emitter,
        task: &Task,
        mode: &ExecMode,
        task_dir: &Path,
        stop: &StopSet,
    ) -> Result<Option<crate::derby::Dossier>> {
        if task.view.as_deref() != Some("derby")
            || !matches!(mode, ExecMode::FirstRun { .. } | ExecMode::Handoff { .. })
        {
            return Ok(None);
        }
        let dossier_path = task_dir.join("derby-dossier.json");
        let scan_ids = self.derby_scan_ids(task);
        let snap = emitter.try_snapshot_hydrating(scan_ids.iter().map(String::as_str))?;
        let arm_tasks = self.derby_arm_tasks(task);
        let cached = if matches!(mode, ExecMode::Handoff { .. }) {
            std::fs::read_to_string(&dossier_path)
                .ok()
                .and_then(|text| serde_json::from_str::<crate::derby::Dossier>(&text).ok())
                // The freeze is evidence-shaped: once a participant is rerun
                // (new patch or new output) or the judge's own rubric/check
                // settings change, the old dossier judges a superseded attempt
                // and must be rebuilt, not reused.
                .filter(|dossier| {
                    crate::derby::frozen_dossier_current(
                        dossier,
                        self.art.dirs.root(),
                        &snap,
                        task,
                        &arm_tasks,
                    )
                })
        } else {
            None
        };
        let dossier = match cached {
            Some(dossier) => dossier,
            None => {
                crate::derby::prepare_dossier(
                    stop,
                    self.art.dirs.root(),
                    &snap.run_id,
                    task,
                    &self.flow,
                    &snap,
                    &arm_tasks,
                    now_secs(),
                )
                .await?
            }
        };
        // The dossier is frozen for the whole attempt: repair resumes in later
        // t* attempt directories must judge the same evidence rather than
        // re-running checks or re-reading a moving arm artifact.
        artifacts::write_atomic(
            &task_dir.join("derby-dossier.json"),
            &serde_json::to_vec_pretty(&dossier)?,
        )?;
        Ok(Some(dossier))
    }

    /// Render the DAG-facing prompt or follow-up after the core has prepared
    /// the workspace. This is the thin adapter's template hook: dependency
    /// outputs, patch notes, team context, skills and Derby evidence never
    /// enter the generic process engine.
    #[allow(clippy::too_many_arguments)]
    async fn render_pipeline_prompt(
        &self,
        emitter: &Emitter,
        task: &Task,
        mode: &ExecMode,
        conn: &Connector,
        supervision: Option<&Settings>,
        stop: &StopSet,
        workspace: core::PromptContext,
    ) -> Result<String> {
        let mode_with_notes = pipeline_mode_with_patch_notes(mode, &workspace.skipped_patches);
        let mode = mode_with_notes.as_ref().unwrap_or(mode);
        let scripted = conn.id == "echo" || conn.id == "prompt";
        if !scripted {
            if let ExecMode::Resume(_, human) = mode {
                return Ok(human.clone());
            }
        }
        let derby_dossier = self
            .prepare_derby_dossier(emitter, task, mode, &workspace.task_dir, stop)
            .await?;
        let skills = self.team_context_and_skills(
            emitter,
            task,
            workspace.has_checkout,
            &conn.id,
            derby_dossier.is_some(),
        )?;
        let ctx = workspace.prompt_ctx();
        match mode {
            ExecMode::FirstRun {
                outputs,
                operator_context,
            }
            | ExecMode::Handoff {
                outputs,
                operator_context,
                ..
            } => {
                let preamble = if !scripted && crate::watchdog::preamble_applies(conn) {
                    supervision.and_then(crate::watchdog::preamble)
                } else {
                    None
                };
                // Clarifications belong in the reconstructed brief itself; the
                // ask protocol still closes the prompt when it applies.
                let extra = match (operator_context.as_deref(), preamble.as_deref()) {
                    (Some(context), Some(protocol)) => Some(format!(
                        "{context}

{protocol}"
                    )),
                    (Some(context), None) => Some(context.to_string()),
                    (None, Some(protocol)) => Some(protocol.to_string()),
                    (None, None) => None,
                };
                match &derby_dossier {
                    Some(dossier) => self.render_derby_prompt(
                        task,
                        outputs,
                        &ctx,
                        extra.as_deref(),
                        skills.as_deref(),
                        dossier,
                    ),
                    None => render_prompt(
                        task,
                        &self.inputs,
                        outputs,
                        &ctx,
                        extra.as_deref(),
                        skills.as_deref(),
                    ),
                }
            }
            ExecMode::Continue {
                outputs,
                operator_context,
                ..
            } => self.continuation_message(
                task,
                outputs,
                &ctx,
                operator_context.as_deref(),
                skills.as_deref(),
                &workspace.cwd,
            ),
            ExecMode::Resume(_, human) => Ok(human.clone()),
            ExecMode::CoddySummary { .. } => unreachable!("summary belongs to a Coddy task"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pipeline_prompt_factory<'a>(
        &'a self,
        emitter: &'a Emitter,
        task: &'a Task,
        mode: &'a ExecMode,
        conn: &'a Connector,
        supervision: Option<&'a Settings>,
        stop: &'a StopSet,
    ) -> core::PromptFactory<'a> {
        Box::new(move |workspace| {
            self.render_pipeline_prompt(emitter, task, mode, conn, supervision, stop, workspace)
                .boxed()
        })
    }

    /// Execute ONE attempt in either mode. This is now only the DAG adapter:
    /// it collects patch dependencies, chooses the Pipeline lifecycle policy,
    /// supplies the DAG prompt factory/token scopes, and maps the structured
    /// core outcome back to the historical tuple used by the supervised driver.
    #[allow(clippy::too_many_arguments)]
    async fn exec_once(
        &self,
        emitter: &Emitter,
        task: &Task,
        mode: &ExecMode,
        nonce: &str,
        supervision: Option<&Settings>,
        supervise_failures: bool,
        stop: &StopSet,
    ) -> Result<(
        Verdict,
        TaskStatus,
        Option<paths::Captured>,
        Option<crate::watchdog::FailureInfo>,
    )> {
        let conn = connector_for(&self.flow, task)?;
        // Continue iterations start in a fresh workspace (the next review
        // round applies upstream patches cleanly). Handoff continuations are
        // the opposite: they retain the prior node's workspace so a restarted
        // agent can pick up its uncommitted/partial work instead of starting
        // over. Both are fresh *executions* for state/artifact purposes.
        let fresh_workspace = matches!(mode, ExecMode::FirstRun { .. } | ExecMode::Continue { .. });
        let fresh_execution = matches!(
            mode,
            ExecMode::FirstRun { .. } | ExecMode::Continue { .. } | ExecMode::Handoff { .. }
        );
        // Handoff reuses an existing workspace when one was really prepared,
        // but a node stopped before its first execution can reach Handoff with
        // no workspace at all. In that case the workspace layer performs the
        // first initialization and needs the same dependency patch list as a
        // fresh run; when a saved workspace exists the list is ignored.
        let deps = if fresh_execution && paths::inherits_patches(task) {
            let snap = emitter.persistence_snapshot();
            let allow_missing_by_node: HashMap<String, Vec<String>> = self
                .tasks()
                .into_iter()
                .filter(|t| !t.allow_missing.is_empty())
                .map(|t| (t.id, t.allow_missing))
                .collect();
            collect_patch_deps(&snap, task, &allow_missing_by_node)
        } else {
            Vec::new()
        };
        let input = match mode {
            ExecMode::FirstRun { .. } | ExecMode::Handoff { .. } => core::TurnInput::Fresh {
                prompt: self.pipeline_prompt_factory(emitter, task, mode, &conn, supervision, stop),
                reset_policy: core::ResetPolicy::PipelineFull,
            },
            ExecMode::Continue {
                source_node,
                session,
                ..
            } => core::TurnInput::Resume {
                session: session.clone(),
                message: self.pipeline_prompt_factory(
                    emitter,
                    task,
                    mode,
                    &conn,
                    supervision,
                    stop,
                ),
                transcript_source_node: Some(source_node.clone()),
                allow_transcript_replay: true,
                reset_policy: core::ResetPolicy::PipelineFull,
                fresh_execution: true,
            },
            ExecMode::Resume(session, _) => core::TurnInput::Resume {
                session: session.clone(),
                message: self.pipeline_prompt_factory(
                    emitter,
                    task,
                    mode,
                    &conn,
                    supervision,
                    stop,
                ),
                transcript_source_node: None,
                allow_transcript_replay: true,
                reset_policy: core::ResetPolicy::PipelineFull,
                fresh_execution: false,
            },
            ExecMode::CoddySummary {
                sessions_dir,
                session_id,
            } => core::TurnInput::CoddySummary {
                sessions_dir: sessions_dir.clone(),
                session_id: session_id.clone(),
            },
        };
        let outcome = self
            .execution_core(emitter)
            .execute_turn(core::TurnRequest {
                task,
                conn: &conn,
                input,
                nonce_hint: nonce,
                workspace: core::WorkspaceStrategy::Pipeline {
                    deps,
                    fresh_workspace,
                },
                token_grant: self.pipeline_token_grant(emitter, task),
                extra_env: env_pairs(&conn, task),
                permission_mode: effective_permission_mode(&self.flow, task),
                supervision,
                supervise_failures,
                stop,
                invocation_id: None,
                write_output_md: false,
                handoff_from: match mode {
                    ExecMode::Handoff { handoff_from, .. } => handoff_from.clone(),
                    _ => None,
                },
            })
            .await?;
        Ok((
            outcome.verdict,
            outcome.status,
            outcome.captured,
            outcome.failure_info,
        ))
    }
}

fn pipeline_mode_with_patch_notes(mode: &ExecMode, skipped_patches: &[String]) -> Option<ExecMode> {
    if skipped_patches.is_empty() {
        return None;
    }
    match mode {
        ExecMode::FirstRun {
            outputs,
            operator_context,
        } => {
            let mut outputs = outputs.clone();
            for id in skipped_patches {
                outputs
                    .entry(id.clone())
                    .or_default()
                    .push_str("\n\n[Zori: this optional dependency's patch did not apply.]");
            }
            Some(ExecMode::FirstRun {
                outputs,
                operator_context: operator_context.clone(),
            })
        }
        ExecMode::Continue {
            source_node,
            session,
            outputs,
            operator_context,
        } => {
            let mut outputs = outputs.clone();
            for id in skipped_patches {
                outputs
                    .entry(id.clone())
                    .or_default()
                    .push_str("\n\n[Zori: this optional dependency's patch did not apply.]");
            }
            Some(ExecMode::Continue {
                source_node: source_node.clone(),
                session: session.clone(),
                outputs,
                operator_context: operator_context.clone(),
            })
        }
        _ => None,
    }
}
