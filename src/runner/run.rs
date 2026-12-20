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

fn blocker_names<'a>(state: &crate::state::RunState, deps: &'a [String]) -> Vec<&'a str> {
    deps.iter()
        .filter(|id| {
            !state.nodes.get(*id).is_some_and(|p| {
                p.status == TaskStatus::Done || (p.optional && p.status.is_terminal())
            })
        })
        .map(String::as_str)
        .collect()
}

/// Collect the transitive upstream `Done` ancestors of `task` in topological
/// post-order (preserving each node's declared `depends_on` order and emitting
/// every ancestor at most once), so diamond DAGs apply each ancestor's
/// incremental `delta.patch` exactly once without conflicts.
fn collect_patch_deps(snap: &crate::state::RunState, task: &Task) -> Vec<(String, bool)> {
    fn visit(
        snap: &crate::state::RunState,
        id: &str,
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
            visit(snap, parent, visited, out);
        }
        out.push((id.to_string(), node.optional));
    }
    let mut visited = std::collections::HashSet::new();
    let mut out = Vec::new();
    for dep in &task.depends_on {
        visit(snap, dep, &mut visited, &mut out);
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

fn outputs_for<'a>(
    state: &crate::state::RunState,
    ids: impl IntoIterator<Item = &'a str>,
) -> HashMap<String, String> {
    ids.into_iter()
        .filter_map(|id| {
            let n = state.nodes.get(id)?;
            let output = if n.status == TaskStatus::Done {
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

fn stale_descendants(state: &mut crate::state::RunState, id: &str, include_skipped: bool) {
    for child in downstream_ids(state, id) {
        let n = state.nodes.get_mut(&child).expect("descendant");
        if n.status == TaskStatus::Done || (include_skipped && n.status == TaskStatus::Skipped) {
            n.status = TaskStatus::Stale;
        }
    }
}

pub(crate) fn claim_node(emitter: &Emitter, id: &str, action: NodeAction) -> Result<(), String> {
    emitter.mutate_control(|st| {
        let n = st.nodes.get(id).ok_or_else(|| format!("no node '{id}'"))?;
        let eligible = match action {
            NodeAction::Steer => matches!(
                n.status,
                TaskStatus::Done | TaskStatus::Stopped | TaskStatus::Failed
            ),
            NodeAction::Rerun => rerunnable(n.status),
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
        if action == NodeAction::Rerun {
            let blockers = blocker_names(st, &n.depends_on);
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
        let retry = action == NodeAction::Rerun && n.status == TaskStatus::Failed;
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
        if action == NodeAction::Rerun {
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
        let parallelism = match (flow.max_parallel, orchestration_parallel) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => Semaphore::MAX_PERMITS,
        }
        .clamp(1, Semaphore::MAX_PERMITS);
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
    fn disarm(&self, id: &str) {
        self.stop_nodes.lock().expect("stop flags").remove(id);
    }

    /// Manifest reason for an attempt that was stopped before it started:
    /// a supervisor shutdown is accounted separately from the operator's stop.
    fn stopped_before_execution(&self) -> String {
        let reason = self.stop_reason();
        if self.shutdown_in_progress() {
            format!("{reason} before the attempt started")
        } else {
            "stopped: stopped by operator before the attempt started".to_string()
        }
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

    fn derby_arm_tasks(&self, task: &Task) -> BTreeMap<String, Task> {
        task.depends_on
            .iter()
            .filter_map(|dep| self.task(dep).map(|t| (dep.clone(), t)))
            .collect()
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
        f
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

    /// The outputs map used to render a node's `in`/`out`: completed nodes give
    /// their stdout; a missing best-effort output resolves to a placeholder.
    /// Other unmet references are render errors.
    #[cfg(test)]
    pub(super) fn outputs_snapshot(&self, emitter: &Emitter) -> HashMap<String, String> {
        let snap = emitter.snapshot();
        outputs_for(&snap, snap.nodes.keys().map(String::as_str))
    }

    fn dependency_outputs(&self, emitter: &Emitter, id: &str) -> Result<HashMap<String, String>> {
        let graph = emitter.persistence_snapshot();
        let upstream: Vec<String> = upstream_ids(&graph, id)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let snap = emitter.try_snapshot_hydrating(upstream.iter().map(String::as_str))?;
        Ok(outputs_for(&snap, upstream.iter().map(String::as_str)))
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
                    let blockers = blocker_names(&snap, &n.depends_on).join(", ");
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
        claim_node(emitter, id, action).map_err(anyhow::Error::msg)?;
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
    pub(crate) async fn continue_claimed(
        &self,
        emitter: &Emitter,
        claim: NodeClaim,
        prior: NodeHandoff,
    ) -> Result<()> {
        let task = self.task(&claim.id).expect("claimed task");
        let context = self.handoff_context(&task, &prior);
        let mode = ExecMode::Handoff {
            outputs: self.dependency_outputs(emitter, &task.id)?,
            operator_context: Some(context),
        };
        self.drive(emitter, claim, task, mode, true).await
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
        text.push_str("## Workspace and artifacts\n");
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
    /// budget, and carrying an exhausted one into the new attempt would pin
    /// `prior_fix` at the cap, so the gate would nudge the fresh block not at
    /// all. (It is `None` on every non-compare node anyway.)
    ///
    /// A compare node's `turns` go too: `build_report` and the gate scan them
    /// from the end, so the prior attempt's block would be served as the fresh
    /// report. Ordinary nodes keep their transcript — a watchdog auto-retry
    /// boots through the same path and its earlier notes ("exit 1") must stay.
    fn reset_node(&self, emitter: &Emitter, id: &str) {
        let view = self.task(id).and_then(|t| t.view);
        let transcript_reset = matches!(view.as_deref(), Some("compare") | Some("derby"));
        let _ = emitter.mutate_node_detail(id, |n| {
            n.session = None;
            n.compare = None;
            n.derby = None;
            n.clear_details(transcript_reset);
            n.exit_code = None;
            n.progress = Default::default();
        });
    }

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
                    if let Err(e) = claim_node(emitter, &id, NodeAction::Rerun) {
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
        emitter.mutate_control(|st| stale_descendants(st, id, true));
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
                    tracked.finish_node(&emitter, &claim, status, None, refresh);
                    Ok(())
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
                        let metrics = n.metrics_mut();
                        metrics.verdict = Some(workspace_error_verdict(error).into());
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
                    if refresh {
                        stale_descendants(st, &claim.id, status == TaskStatus::Done);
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
                        if refresh {
                            stale_descendants(st, &claim.id, status == TaskStatus::Done);
                        }
                    });
                    format!("detail journal unavailable: {e}")
                }
            }
        };
        if status == TaskStatus::Done {
            if let Some(task) = self
                .task(&claim.id)
                .filter(|t| t.view.as_deref() == Some("derby"))
            {
                let scan_ids = Self::detail_scan_ids(&task);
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
        self.art.manifest.record_attempt(
            &task.id,
            &task.harness,
            task.model.clone(),
            task.optional,
            &task.depends_on,
            status.label(),
            AttemptRecord {
                status: status.label().to_string(),
                error: Some(reason.into()),
                exit_code: None,
                started_at: None,
                ended_at: Some(now_secs()),
                cwd: None,
                session: None,
                out: None,
                details: artifacts::AttemptDetails {
                    queued_at: emitter.persistence_snapshot().nodes[&task.id].queued_at,
                    ..Default::default()
                },
            },
        );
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
            let (_, status, captured) = self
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
            } => Some((outputs.clone(), operator_context.clone())),
            _ => None,
        };
        let mut mode = mode;
        let mut verdict_nudged = false;
        let mut continue_fallback_used = false;

        let (status, captured) = loop {
            emitter.set_status(&task.id, TaskStatus::Queued);
            let nonce = mode_nonce(&mode, attempt_no);
            let continue_initial =
                matches!(mode, ExecMode::Continue { .. }) && !continue_fallback_used;
            let executed = self
                .exec_once(emitter, task, &mode, &nonce, Some(&settings), !manual, stop)
                .await;
            let (verdict, status, captured) = match executed {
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
                Verdict::Retry(reason) if retries_left > 0 => {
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
                        Some((outputs, base_context)) => {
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
        let computed = crate::derby::blinding(&snap.run_id, &task.id, &task.depends_on);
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
                let (arms, patches) = crate::derby::gather_arms(
                    &run_root,
                    &snap,
                    task,
                    &self.flow,
                    &arm_tasks,
                    &blind,
                    now_secs(),
                );
                let overlap = crate::derby::overlap(&arms);
                crate::derby::Dossier {
                    arms,
                    patches,
                    overlap,
                    rubric: crate::derby::effective_rubric(task.in_text()),
                    blinding: blind.clone(),
                    check: crate::derby::ReportCheck {
                        command: task.check.clone(),
                        timeout_secs: crate::derby::DEFAULT_CHECK_SECS,
                        ran: task.check.as_deref().is_some_and(|c| !c.trim().is_empty()),
                    },
                    evidence: crate::derby::evidence_fingerprint(&run_root, &snap, task),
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

    async fn wait_for_answers(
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
        anyhow::ensure!(
            accepted,
            "question is closed, already answered, or requires a question_id"
        );
        self.answers.notify_waiters();
        Ok(())
    }

    /// Execute ONE attempt in either mode, writing
    /// status/transcript/output/artifacts and returning the recorded verdict. An `Err` is a
    /// driver-level failure (bad argv, unresolvable prompt).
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
    ) -> Result<(Verdict, TaskStatus, Option<paths::Captured>)> {
        let permit = tokio::select! {
            biased;
            _ = stop.fired() => None,
            permit = self.permits.acquire() => Some(permit.expect("semaphore closed")),
        };
        let Some(permit) = permit.filter(|_| !stop.is_fired()) else {
            let reason = self.stopped_before_execution();
            self.record_no_execution(emitter, task, TaskStatus::Stopped, &reason);
            return Ok((Verdict::Stopped, TaskStatus::Stopped, None));
        };
        let conn = connector_for(&self.flow, task)?;
        let timeout = timeout_for(task, self.default_timeout);
        let queued_at = emitter.persistence_snapshot().nodes[&task.id].queued_at;

        // The task's subtree + isolated work dir + attempt dir (r0/r1/… for
        // fresh attempts, t<secs> per steer/watchdog resume — the old flat
        // nonce-suffixed names, now one directory per attempt).
        let task_dir = self.art.dirs.ensure_task(&task.id)?;
        let journal = self.art.manifest.snapshot();
        let (attempt_dir, attempt_nonce) =
            self.art.dirs.claim_attempt(&task.id, nonce, |nonce| {
                journal
                    .tasks
                    .get(&task.id)
                    .is_some_and(|entry| entry.attempts.contains_key(nonce))
            })?;
        let is_retry = nonce.starts_with('r') && nonce != "r0";
        let nonce = attempt_nonce;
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
            collect_patch_deps(&snap, task)
        } else {
            Vec::new()
        };
        let workspace = self
            .art
            .prepare_workspace(
                self.flow.cwd.clone(),
                task.clone(),
                deps,
                fresh_workspace,
                attempt_dir.clone(),
            )
            .await;
        let paths::AttemptWorkspace {
            cwd,
            flag: flag_cwd,
            work: work_dir,
            checkout,
            fallback,
            skipped_patches,
            execution_env,
        } = match workspace {
            Ok(workspace) => workspace,
            Err(error) => {
                if fresh_workspace {
                    emitter.mutate_control(|st| {
                        st.nodes
                            .get_mut(&task.id)
                            .expect("claimed node")
                            .metrics_mut()
                            .workspace_fallback = None;
                    });
                }
                tokio::fs::write(attempt_dir.join("err.txt"), format!("{error:#}")).await?;
                self.art.manifest.record_attempt(
                    &task.id,
                    &task.harness,
                    task.model.clone(),
                    task.optional,
                    &task.depends_on,
                    &nonce,
                    AttemptRecord {
                        status: "failed".into(),
                        error: Some(format!("{error:#}")),
                        exit_code: None,
                        started_at: None,
                        ended_at: Some(now_secs()),
                        cwd: None,
                        session: None,
                        out: None,
                        details: artifacts::AttemptDetails {
                            queued_at,
                            verdict: Some(workspace_error_verdict(&error).into()),
                            process: None,
                            ..Default::default()
                        },
                    },
                );
                return Err(error);
            }
        };
        emitter.mutate_control(|st| {
            let node = st.nodes.get_mut(&task.id).expect("claimed node");
            node.metrics_mut().workspace_fallback = fallback.clone();
        });
        let ctx = PromptCtx {
            run_dir: Some(self.art.dirs.root().to_path_buf()),
            task_dir: Some(task_dir.clone()),
            work_dir: Some(work_dir.clone()),
            project_dir: self.art.project_dir.clone(),
        };
        let mode_with_patch_notes =
            match mode {
                ExecMode::FirstRun {
                    outputs,
                    operator_context,
                } if !skipped_patches.is_empty() => {
                    let mut outputs = outputs.clone();
                    for id in skipped_patches {
                        outputs.entry(id).or_default().push_str(
                            "\n\n[Zori: this optional dependency's patch did not apply.]",
                        );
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
                } if !skipped_patches.is_empty() => {
                    let mut outputs = outputs.clone();
                    for id in skipped_patches {
                        outputs.entry(id).or_default().push_str(
                            "\n\n[Zori: this optional dependency's patch did not apply.]",
                        );
                    }
                    Some(ExecMode::Continue {
                        source_node: source_node.clone(),
                        session: session.clone(),
                        outputs,
                        operator_context: operator_context.clone(),
                    })
                }
                _ => None,
            };
        let mode = mode_with_patch_notes.as_ref().unwrap_or(mode);
        if let Some(reason) = &fallback {
            emitter.emit(RunEvent::Notice(
                &task.id,
                &format!("Git worktree unavailable, using scratch: {reason}"),
            ));
        }

        // A derby judge never sees the standard dependency sections. Before
        // its first spawn zori runs the objective check in every arm worktree
        // and freezes the blind dossier; repair turns reuse the same session
        // and therefore the same frozen evidence. A handoff continuation is a
        // fresh session, so it must be primed with that dossier too: reuse the
        // frozen copy when the earlier attempt left one, and only build a new
        // one when the judge never got far enough to create it.
        let derby_dossier = if task.view.as_deref() == Some("derby")
            && matches!(mode, ExecMode::FirstRun { .. } | ExecMode::Handoff { .. })
        {
            let dossier_path = task_dir.join("derby-dossier.json");
            let scan_ids = Self::detail_scan_ids(task);
            let snap = emitter.try_snapshot_hydrating(scan_ids.iter().map(String::as_str))?;
            let cached = if matches!(mode, ExecMode::Handoff { .. }) {
                std::fs::read_to_string(&dossier_path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<crate::derby::Dossier>(&text).ok())
                    // The freeze is evidence-shaped: once a participant is
                    // rerun (new patch or new output) or the judge's own
                    // rubric/check settings change, the old dossier judges a
                    // superseded attempt and must be rebuilt, not reused.
                    .filter(|dossier| {
                        crate::derby::frozen_dossier_current(
                            dossier,
                            self.art.dirs.root(),
                            &snap,
                            task,
                        )
                    })
            } else {
                None
            };
            match cached {
                Some(dossier) => Some(dossier),
                None => {
                    let arm_tasks = self.derby_arm_tasks(task);
                    Some(
                        crate::derby::prepare_dossier(
                            stop,
                            self.art.dirs.root(),
                            &snap.run_id,
                            &task.id,
                            task,
                            &self.flow,
                            &snap,
                            &arm_tasks,
                            now_secs(),
                        )
                        .await?,
                    )
                }
            }
        } else {
            None
        };
        if let Some(dossier) = &derby_dossier {
            // The dossier is frozen for the whole attempt: repair resumes in
            // later t* attempt directories must judge the same evidence rather
            // than re-running checks or re-reading a moving arm artifact.
            artifacts::write_atomic(
                &task_dir.join("derby-dossier.json"),
                &serde_json::to_vec_pretty(dossier)?,
            )?;
        }

        // The scripted harnesses — `echo` (test probe) and `prompt` (the
        // starting block) — run no process; `prompt` shares the path because
        // its output is likewise just the rendered prompt. The whole steer
        // path stays exercisable in tests without a model, and the scripted
        // reply is recorded like any harness's attempt. Neither gets the
        // ask-protocol preamble: echo's reply is the prompt verbatim (and
        // tests assert byte-exact outputs), the prompt block is data.
        if conn.id == "echo" || conn.id == "prompt" {
            let started_at = now_secs();
            if fresh_execution {
                self.reset_node(emitter, &task.id);
            }
            emitter.start_execution(&task.id, started_at);
            // Skills DO ride the echo/prompt path (unlike the preamble): a
            // `prompt` node is the rendered prompt as data, so an attached
            // skill is exactly what should materialise there. No-skill tasks
            // render None, so echo's byte-exact test outputs are unaffected.
            let skills = self.team_context_and_skills(
                emitter,
                task,
                checkout.is_some(),
                &conn.id,
                derby_dossier.is_some(),
            )?;
            let reply = match mode {
                ExecMode::FirstRun {
                    outputs,
                    operator_context,
                }
                | ExecMode::Handoff {
                    outputs,
                    operator_context,
                } => match &derby_dossier {
                    Some(dossier) => self.render_derby_prompt(
                        task,
                        outputs,
                        &ctx,
                        operator_context.as_deref(),
                        skills.as_deref(),
                        dossier,
                    )?,
                    None => render_prompt(
                        task,
                        &self.inputs,
                        outputs,
                        &ctx,
                        operator_context.as_deref(),
                        skills.as_deref(),
                    )?,
                },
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
                    &cwd,
                )?,
                ExecMode::Resume(_, human) => human.clone(),
                ExecMode::CoddySummary { .. } => unreachable!("summary belongs to a Coddy task"),
            };
            emitter.end_execution(&task.id, now_secs());
            drop(permit);
            if supervision.is_some_and(|s| s.ask && !s.unattended) {
                publish_questions(emitter, &task.id, &reply, &mut None);
            }
            let verdict = attempt_verdict(
                &Attempt {
                    reply: &reply,
                    success: true,
                    timed_out: false,
                    exit_code: Some(0),
                },
                supervision.filter(|_| supervise_failures),
                true,
            );
            let verdict = question_verdict(
                emitter,
                &task.id,
                verdict,
                true,
                supervision.is_some_and(|s| s.unattended),
            );
            let error = verdict_failure(&verdict);
            let status = attempt_status(&verdict, error.is_some(), supervision);
            let _ = tokio::fs::write(attempt_dir.join("prompt.txt"), &reply).await;
            let _ = tokio::fs::write(attempt_dir.join("out.txt"), &reply).await;
            let stderr =
                paths::workspace_stderr(error.clone().unwrap_or_default(), fallback.as_deref());
            let _ = tokio::fs::write(attempt_dir.join("err.txt"), &stderr).await;
            let captured = paths::capture(checkout, &attempt_dir).await;
            let unattended_asks = unattended_asks(supervision, &verdict, &reply);
            let ended_at = now_secs();
            let session = Some(SessionRef::Echo);
            self.persist_attempt(
                task,
                &nonce,
                &attempt_dir,
                AttemptMeta {
                    harness: conn.id.clone(),
                    model: task.model.clone(),
                    argv: vec![],
                    env_keys: env_keys(&conn, task),
                    status: status.label().to_string(),
                    exit_code: None,
                    started_at: Some(started_at),
                    ended_at: Some(ended_at),
                    cwd: Some(cwd.clone()),
                    prompt_sha256: artifacts::sha256_hex(reply.as_bytes()),
                    details: artifacts::AttemptDetails {
                        queued_at,
                        verdict: Some(verdict_label(&verdict).into()),
                        process: None,
                        ..Default::default()
                    },
                    runtime: Some(artifacts::AttemptRuntime::current()),
                },
                error.clone(),
                Some(&reply),
                session.clone(),
            );
            let _ = emitter.mutate_node_detail(&task.id, |n| {
                n.session = session;
                n.push_turn(Role::Agent, reply.clone());
                n.replace_output(reply.clone());
                n.replace_stderr(stderr);
                let metrics = n.metrics_mut();
                metrics.retries += u32::from(is_retry);
                metrics.asks = metrics.asks.saturating_add(unattended_asks);
                commit_attempt(n, status, &verdict, ended_at);
            });
            return Ok((verdict, status, captured?));
        }

        // Build the argv: first-run via plan()+track_args, resume via resume_plan.
        // The ask-protocol preamble rides on first-run prompts of real agents
        // only (echo/prompt are handled above).
        // Legacy one-shot OpenCode flows may still carry `args: [--auto]` or
        // `--auto=false`. On the ACP transport those booleans are approval
        // policy, not argv: an explicit task `permission_mode` wins, then the
        // task's legacy args, then the flow default.
        let effective_mode = effective_permission_mode(&self.flow, task);
        let (mut sp, harness_session, prompt) = match &mode {
            ExecMode::FirstRun {
                outputs,
                operator_context,
            }
            | ExecMode::Handoff {
                outputs,
                operator_context,
            } => {
                let preamble = if crate::watchdog::preamble_applies(&conn) {
                    supervision.and_then(crate::watchdog::preamble)
                } else {
                    None
                };
                // Clarifications belong in the reconstructed brief itself;
                // the ask protocol still closes the prompt when it applies.
                let extra = match (operator_context.as_deref(), preamble.as_deref()) {
                    (Some(context), Some(protocol)) => Some(format!("{context}\n\n{protocol}")),
                    (Some(context), None) => Some(context.to_string()),
                    (None, Some(protocol)) => Some(protocol.to_string()),
                    (None, None) => None,
                };
                let skills = self.team_context_and_skills(
                    emitter,
                    task,
                    checkout.is_some(),
                    &conn.id,
                    derby_dossier.is_some(),
                )?;
                let prompt = match &derby_dossier {
                    Some(dossier) => self.render_derby_prompt(
                        task,
                        outputs,
                        &ctx,
                        extra.as_deref(),
                        skills.as_deref(),
                        dossier,
                    )?,
                    None => render_prompt(
                        task,
                        &self.inputs,
                        outputs,
                        &ctx,
                        extra.as_deref(),
                        skills.as_deref(),
                    )?,
                };
                let mut sp = connectors::plan_with_mode(
                    &conn,
                    task,
                    &prompt,
                    flag_cwd.as_deref(),
                    effective_mode,
                )?;
                // Coddy: mint a fixed session id and isolate it so a sibling
                // task in the same cwd can never be the "most recent".
                // Review M5: merged at the `--` terminator, not appended —
                // a dash-first prompt makes `plan()` close options early, and
                // a blind extend would bury these very flags among positional
                // text (JSON-streaming harnesses would never emit their session
                // key, silently killing tracked capture).
                let session = if conn.id == "coddy" {
                    let sid =
                        new_coddy_session_id(&emitter.persistence_snapshot().run_id, &task.id);
                    connectors::insert_track_args(
                        &mut sp.argv,
                        connectors::track_args(&conn, &sid, &self.sessions_dir),
                    );
                    Some(SessionRef::Coddy {
                        sessions_dir: self.sessions_dir.clone(),
                        session_id: sid,
                    })
                } else if conn.id == "pi" {
                    // pi embeds the id in its filename alongside a timestamp.
                    // The run already has its own directory, so a per-attempt
                    // nonce suffices even for long flow and node names.
                    let sid = format!("pi_{}", artifacts::next_millis());
                    connectors::insert_track_args(
                        &mut sp.argv,
                        connectors::track_args(&conn, &sid, &self.sessions_dir),
                    );
                    Some(SessionRef::Pi {
                        sessions_dir: self.sessions_dir.clone(),
                        session_id: sid,
                    })
                } else if conn.transcript_chat {
                    Some(SessionRef::Transcript {
                        attempt: nonce.clone(),
                    })
                } else {
                    // Request the stream format for the reply and session key.
                    connectors::insert_track_args(
                        &mut sp.argv,
                        connectors::track_args(&conn, "", &self.sessions_dir),
                    );
                    None
                };
                (sp, session, prompt)
            }
            ExecMode::Continue {
                source_node,
                session,
                outputs,
                operator_context,
            } => {
                let skills = self.team_context_and_skills(
                    emitter,
                    task,
                    checkout.is_some(),
                    &conn.id,
                    derby_dossier.is_some(),
                )?;
                let follow = self.continuation_message(
                    task,
                    outputs,
                    &ctx,
                    operator_context.as_deref(),
                    skills.as_deref(),
                    &cwd,
                )?;
                if let SessionRef::Transcript { attempt } = session {
                    anyhow::ensure!(
                        conn.transcript_chat,
                        "transcript chat disabled for {}",
                        conn.id
                    );
                    anyhow::ensure!(
                        Path::new(attempt).file_name() == Some(attempt.as_ref()),
                        "invalid attempt id"
                    );
                    // Transcript-backed harnesses have no server-side session:
                    // the previous iteration therefore has to be reconstructed
                    // from the SOURCE node's attempt directory. Reading
                    // task.id here would either miss or accidentally reuse the
                    // new iteration's own empty attempt.
                    let previous = self.art.dirs.attempt_dir(source_node, attempt);
                    let prior_prompt = tokio::fs::read_to_string(previous.join("prompt.txt"))
                        .await
                        .context("reading the previous iteration conversation prompt")?;
                    let reply = tokio::fs::read_to_string(previous.join("out.txt"))
                        .await
                        .context("reading the previous iteration agent reply")?;
                    let protocol = if prior_prompt.contains("# Operator communication protocol") {
                        None
                    } else {
                        supervision.and_then(crate::watchdog::preamble)
                    };
                    let prompt = format!(
                        "{prior_prompt}
{}
# Previous assistant reply
{reply}

# Follow-up message
{follow}

Continue the task from this exchange and the work already in this directory.",
                        protocol.as_deref().unwrap_or("")
                    );
                    let mut continued = conn.clone();
                    if continued.prompt_file_flag.is_some()
                        && continued.prompt_via == PromptVia::Arg
                    {
                        continued.prompt_via = PromptVia::File;
                    }
                    let sp = connectors::plan_with_mode(
                        &continued,
                        task,
                        &prompt,
                        flag_cwd.as_deref(),
                        effective_mode,
                    )?;
                    (
                        sp,
                        Some(SessionRef::Transcript {
                            attempt: nonce.clone(),
                        }),
                        prompt,
                    )
                } else {
                    let sp = connectors::resume_plan_with_options(
                        &conn,
                        session,
                        &follow,
                        Some(&cwd),
                        &task.args,
                        task.model.as_deref(),
                        effective_mode,
                    )?;
                    // Keep the original session handle: subsequent steers and
                    // watchdog turns belong to the same continued conversation.
                    (sp, Some(session.clone()), follow)
                }
            }
            ExecMode::Resume(SessionRef::Transcript { attempt }, human) => {
                anyhow::ensure!(
                    conn.transcript_chat,
                    "transcript chat disabled for {}",
                    conn.id
                );
                anyhow::ensure!(
                    Path::new(attempt).file_name() == Some(attempt.as_ref()),
                    "invalid attempt id"
                );
                let previous = self.art.dirs.attempt_dir(&task.id, attempt);
                let prior_prompt = tokio::fs::read_to_string(previous.join("prompt.txt"))
                    .await
                    .context("reading the previous conversation prompt")?;
                let reply = tokio::fs::read_to_string(previous.join("out.txt"))
                    .await
                    .context("reading the previous agent reply")?;
                let protocol = if prior_prompt.contains("# Operator communication protocol") {
                    None
                } else {
                    supervision.and_then(crate::watchdog::preamble)
                };
                let prompt = format!("{prior_prompt}\n{}\n# Previous assistant reply\n{reply}\n\n# Follow-up message\n{human}\n\nContinue the task from this exchange and the work already in this directory.", protocol.as_deref().unwrap_or(""));
                let mut continued = conn.clone();
                if continued.prompt_file_flag.is_some() && continued.prompt_via == PromptVia::Arg {
                    continued.prompt_via = PromptVia::File;
                }
                let sp = connectors::plan_with_mode(
                    &continued,
                    task,
                    &prompt,
                    flag_cwd.as_deref(),
                    effective_mode,
                )?;
                (
                    sp,
                    Some(SessionRef::Transcript {
                        attempt: nonce.clone(),
                    }),
                    prompt,
                )
            }
            ExecMode::Resume(session, human) => {
                let sp = connectors::resume_plan_with_options(
                    &conn,
                    session,
                    human,
                    Some(&cwd),
                    &task.args,
                    task.model.as_deref(),
                    effective_mode,
                )?;
                // Reuse the stored session handle (context must persist).
                (sp, Some(session.clone()), human.clone())
            }
            ExecMode::CoddySummary {
                sessions_dir,
                session_id,
            } => {
                let prompt = crate::watchdog::CODDY_SUMMARY;
                let mut sp = connectors::plan_with_mode(
                    &conn,
                    task,
                    prompt,
                    flag_cwd.as_deref(),
                    effective_mode,
                )?;
                connectors::insert_track_args(
                    &mut sp.argv,
                    connectors::track_args(&conn, session_id, sessions_dir),
                );
                let session = SessionRef::Coddy {
                    sessions_dir: sessions_dir.clone(),
                    session_id: session_id.clone(),
                };
                (sp, Some(session), prompt.to_owned())
            }
        };

        // The attempt's prompt: the rendered prompt on a first run, the human
        // message on a steer. Kept forever (provenance); File-mode harnesses
        // get its path substituted into argv, replacing the deleted temp file.
        tokio::fs::write(attempt_dir.join("prompt.txt"), &prompt)
            .await
            .with_context(|| "writing prompt file")?;
        if sp.file_prompt.is_some() {
            // The runs root is often relative (`zori-runs`) and the child
            // resolves argv paths against ITS cwd (the task work dir), so the
            // prompt-file path must be absolute — a relative one exits the CLI
            // before it ever reads the prompt.
            let prompt_path = artifacts::absolute(&attempt_dir.join("prompt.txt"));
            for tok in sp.argv.iter_mut() {
                if tok == "__ZORI_PROMPT_FILE__" {
                    *tok = prompt_path.display().to_string();
                }
            }
        }

        if stop.is_fired() {
            let reason = self.stopped_before_execution();
            let _ = tokio::fs::write(attempt_dir.join("err.txt"), &reason).await;
            self.persist_attempt(
                task,
                &nonce,
                &attempt_dir,
                AttemptMeta {
                    harness: conn.id.clone(),
                    model: task.model.clone(),
                    argv: sp.argv,
                    env_keys: env_keys(&conn, task),
                    status: "stopped".into(),
                    exit_code: None,
                    started_at: None,
                    ended_at: Some(now_secs()),
                    cwd: Some(cwd),
                    prompt_sha256: artifacts::sha256_hex(prompt.as_bytes()),
                    details: artifacts::AttemptDetails {
                        queued_at,
                        verdict: Some("stopped".into()),
                        process: None,
                        ..Default::default()
                    },
                    runtime: Some(artifacts::AttemptRuntime::current()),
                },
                Some(reason),
                None,
                None,
            );
            return Ok((Verdict::Stopped, TaskStatus::Stopped, None));
        }
        if fresh_execution {
            self.reset_node(emitter, &task.id);
        }

        // Record the session handle before spawning, so even a crash keeps the
        // id (the transcript still shows captured stdout; the id survives).
        if let Some(sess) = &harness_session {
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(&task.id) {
                    n.session = Some(sess.clone());
                }
            });
        }

        // ZORI_* context first, connector/task env can override, then runtime
        // identity/control vars (which belong to zori and cannot be spoofed by
        // task env).
        let run_id = emitter.persistence_snapshot().run_id.clone();
        let mut env = artifacts::task_env(
            self.art.dirs.root(),
            &task_dir,
            &work_dir,
            self.art.project_dir.as_deref(),
        );
        crate::runner::env::extend_env_pairs(&mut env, execution_env.pairs());
        crate::runner::env::extend_env_pairs(&mut env, env_pairs(&conn, task));
        env.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                crate::control::ENV_RUN_ID
                    | crate::control::ENV_NODE_ID
                    | crate::control::ENV_ENDPOINT
                    | crate::control::ENV_TOKEN
            )
        });
        env.push((crate::control::ENV_RUN_ID.into(), run_id.clone()));
        env.push((crate::control::ENV_NODE_ID.into(), task.id.clone()));
        let agent_token = if let Some(ctrl) = &self.control {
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
            let issued = ctrl.tokens.issue(crate::control::AgentClaims {
                run_id,
                node_id: task.id.clone(),
                scopes,
                depth,
            })?;
            env.push((crate::control::ENV_ENDPOINT.into(), ctrl.endpoint.clone()));
            env.push((crate::control::ENV_TOKEN.into(), issued.token().to_string()));
            Some(issued)
        } else {
            None
        };

        let summarizing = matches!(mode, ExecMode::CoddySummary { .. });
        // Print-mode activity feeds the card independently of deadline policy.
        let coddy_live = matches!(harness_session.as_ref(), Some(SessionRef::Coddy { .. }));
        let extend = supervision.is_some_and(|s| s.extend_on_progress && conn.is_agent);
        let activity = Activity::new(harness_session.as_ref()).extend(extend);
        #[cfg(test)]
        if let Some(probe) = &self.pre_spawn_probe {
            probe(&task.id);
        }
        let ask_enabled = supervision.is_some_and(|s| {
            !summarizing && s.ask && !s.unattended && crate::watchdog::preamble_applies(&conn)
        });
        let ask_timeout_secs = supervision.map_or(0, |s| s.ask_timeout_secs);
        let (out_res, acp_result) = if conn.acp {
            let resume_sid = match &harness_session {
                Some(SessionRef::Acp { harness, id }) if harness == &conn.id => Some(id.as_str()),
                _ => None,
            };
            let cost_baseline = match &harness_session {
                Some(SessionRef::Acp { harness, id }) if harness == &conn.id => emitter
                    .persistence_snapshot()
                    .acp_session_costs
                    .get(&conn.id)
                    .and_then(|by_session| by_session.get(id))
                    .copied(),
                _ => None,
            };
            let acp_spec =
                acp_exec::AcpHarnessSpec::new(&conn.id, conn.model_flag.is_none(), cost_baseline);
            match acp_exec::spawn_acp(
                &sp.program,
                &sp.argv,
                &prompt,
                &cwd,
                &env,
                acp_spec,
                timeout,
                &task.id,
                emitter,
                extend.then_some(activity),
                resume_sid,
                task.model.as_deref(),
                effective_mode,
                ask_enabled,
                ask_timeout_secs,
                &self.answers,
                stop,
            )
            .await
            {
                Ok(acp_out) => (
                    Ok(acp_out.tracked),
                    Some((
                        acp_out.reply,
                        acp_out.session_id,
                        acp_out.usage,
                        acp_out.stream_error,
                        acp_out.streamed_turn,
                        acp_out.unattended_asks,
                    )),
                ),
                Err(e) => (Err(e), None),
            }
        } else {
            let out = spawn_captured(
                &sp.program,
                &sp.argv,
                conn.prompt_via,
                sp.stdin_prompt.as_deref(),
                Some(&cwd),
                &env,
                timeout,
                &task.id,
                emitter,
                (coddy_live || extend).then_some(activity),
                ask_enabled.then(|| conn.id.clone()),
                stop,
            )
            .await;
            (out, None)
        };

        drop(agent_token);
        drop(permit);

        let env_keys = env_keys(&conn, task);
        let mut out = match out_res {
            Ok(out) => out,
            Err(e) => {
                let reason = format!("{e:#}");
                let _ = tokio::fs::write(attempt_dir.join("err.txt"), &reason).await;
                self.persist_attempt(
                    task,
                    &nonce,
                    &attempt_dir,
                    AttemptMeta {
                        harness: conn.id.clone(),
                        model: task.model.clone(),
                        argv: sp.argv,
                        env_keys,
                        status: "failed".into(),
                        exit_code: None,
                        started_at: emitter.persistence_snapshot().nodes[&task.id].started_at,
                        ended_at: Some(now_secs()),
                        cwd: Some(cwd),
                        prompt_sha256: artifacts::sha256_hex(prompt.as_bytes()),
                        details: artifacts::AttemptDetails {
                            queued_at,
                            verdict: Some("driver-error".into()),
                            process: None,
                            ..Default::default()
                        },
                        runtime: Some(artifacts::AttemptRuntime::current()),
                    },
                    Some(reason),
                    None,
                    None,
                );
                return Err(e);
            }
        };
        // The spawn gate refused this attempt after admission: no child ever
        // started, so there is no execution span to close and no output to
        // judge. Account it like any other stop that landed before execution.
        if out.started_at.is_none() {
            let reason = self.stopped_before_execution();
            self.record_no_execution(emitter, task, TaskStatus::Stopped, &reason);
            return Ok((Verdict::Stopped, TaskStatus::Stopped, None));
        }

        // Turn the raw capture into (a) what flows downstream and (b) the
        // transcript line. Only assistant text from JSONL goes downstream.
        let mut accepted_warning = None;
        let mut usage = connectors::CliUsage::default();
        let mut streamed_turn = false;
        let mut acp_unattended_asks: u32 = 0;
        let (agent_reply, final_reply, resolved_session, stream_error) =
            if let Some((reply, acp_sid, acp_usage, acp_err, did_stream, perm_asks)) = acp_result {
                usage = acp_usage;
                streamed_turn = did_stream;
                acp_unattended_asks = perm_asks;
                let sess = acp_sid.map(|id| SessionRef::Acp {
                    harness: conn.id.clone(),
                    id,
                });
                (reply, None, sess.or(harness_session), acp_err)
            } else {
                match conn.id.as_str() {
                    "codex" => {
                        let mut ev = connectors::parse_codex_jsonl(&out.stdout);
                        usage = std::mem::take(&mut ev.usage);
                        let error = ev.error.or_else(|| {
                            (!ev.turn_completed && !ev.agent_messages.is_empty())
                                .then(|| "Codex stream ended before turn.completed".to_owned())
                        });
                        let sess = ev
                            .thread_id
                            .map(|thread_id| SessionRef::Codex { thread_id });
                        (
                            ev.agent_messages.join("\n\n"),
                            ev.agent_messages.pop(),
                            sess.or(harness_session),
                            error,
                        )
                    }
                    "opencode" => {
                        let mut ev = connectors::parse_opencode_jsonl(&out.stdout);
                        usage = std::mem::take(&mut ev.usage);
                        let final_reply = ev.agent_texts[ev.final_step_start..].join("\n\n");
                        let facts = Attempt {
                            reply: &final_reply,
                            success: out.success,
                            timed_out: out.timed_out,
                            exit_code: out.exit_code,
                        };
                        let accept = supervision
                            .is_some_and(|s| s.ask || s.retry > 0 || s.nudges > 0)
                            && crate::watchdog::accept_opencode_report(&facts, &ev);
                        let sess = ev.session_id.map(|session_id| SessionRef::Acp {
                            harness: "opencode".into(),
                            id: session_id,
                        });
                        if accept {
                            accepted_warning = ev.late_input_error;
                            (
                                final_reply.clone(),
                                Some(final_reply),
                                sess.or(harness_session),
                                None,
                            )
                        } else {
                            let error = ev.error.or(ev.late_input_error).or_else(|| {
                                ev.step_open
                                    .then(|| "OpenCode stream ended before step_finish".to_owned())
                            });
                            (
                                ev.agent_texts.join("\n\n"),
                                Some(final_reply),
                                sess.or(harness_session),
                                error,
                            )
                        }
                    }
                    "claude" => {
                        let mut ev = connectors::parse_claude_jsonl(&out.stdout);
                        usage = std::mem::take(&mut ev.usage);
                        let error = ev.error.or_else(|| {
                            ((out.success || !ev.agent_texts.is_empty()) && ev.result.is_none())
                                .then(|| "Claude Code stream ended before result".to_owned())
                        });
                        let session = ev
                            .session_id
                            .map(|session_id| SessionRef::Claude { session_id });
                        let reply = ev
                            .result
                            .filter(|text| !text.trim().is_empty())
                            .unwrap_or_else(|| ev.agent_texts.join("\n\n"));
                        (reply, None, session.or(harness_session), error)
                    }
                    "pi" => {
                        let mut ev = connectors::parse_pi_jsonl(&out.stdout);
                        usage = std::mem::take(&mut ev.usage);
                        let error = ev.error.or_else(|| {
                            if !out.success {
                                return None; // Preserve pi startup errors and the exit status.
                            }
                            if !ev.completed {
                                return Some("pi stream ended before agent_settled".to_owned());
                            }
                            let expected = match &harness_session {
                                Some(SessionRef::Pi { session_id, .. }) => {
                                    Some(session_id.as_str())
                                }
                                _ => None,
                            };
                            if ev.session_id.is_none() || ev.session_id.as_deref() != expected {
                                return Some(
                                    "pi stream did not confirm the requested session id".to_owned(),
                                );
                            }
                            ev.final_text
                                .is_none()
                                .then(|| "pi stream has no final assistant message".to_owned())
                        });
                        let reply = if error.is_some() || !out.success {
                            ev.agent_texts.join("\n\n")
                        } else {
                            ev.final_text.clone().unwrap_or_default()
                        };
                        (reply, ev.final_text, harness_session, error)
                    }
                    "qwen" => {
                        let mut ev = connectors::parse_qwen_jsonl(&out.stdout);
                        usage = std::mem::take(&mut ev.usage);
                        let error = ev.error.or_else(|| {
                            (!ev.result_received && out.success)
                                .then(|| "Qwen Code stream ended before its result".to_owned())
                        });
                        let sess = ev
                            .session_id
                            .map(|session_id| SessionRef::Qwen { session_id });
                        if ev.agent_texts.is_empty() {
                            ev.agent_texts.extend(ev.result_text);
                        }
                        let final_reply = ev.agent_texts[ev.final_message_start..].join("\n\n");
                        (
                            ev.agent_texts.join("\n\n"),
                            Some(final_reply),
                            sess.or(harness_session),
                            error,
                        )
                    }
                    "agy" => {
                        let mut ev = connectors::parse_agy_jsonl(&out.stdout);
                        usage = std::mem::take(&mut ev.usage);
                        let error = ev.error.or_else(|| {
                            ((out.success || !ev.agent_texts.is_empty()) && !ev.result_received)
                                .then(|| "Antigravity stream ended before result".to_owned())
                        });
                        let sess = ev
                            .session_id
                            .map(|conversation_id| SessionRef::Agy { conversation_id });
                        let reply = ev
                            .result
                            .filter(|text| !text.trim().is_empty())
                            .unwrap_or_else(|| ev.agent_texts.join("\n\n"));
                        (reply, None, sess.or(harness_session), error)
                    }
                    _ => (out.stdout.clone(), None, harness_session, None),
                }
            };
        let facts = Attempt {
            reply: final_reply.as_deref().unwrap_or(&agent_reply),
            success: (out.success || accepted_warning.is_some()) && !out.timed_out,
            timed_out: out.timed_out,
            exit_code: out.exit_code,
        };
        // Arbitrary command harnesses can legitimately produce files and no stdout.
        let supervision = supervision.filter(|_| crate::watchdog::preamble_applies(&conn));
        let harness_verdict = match conn.id.as_str() {
            "coddy" => crate::watchdog::coddy_verdict(&facts, &out.stderr, summarizing),
            _ if !out.timed_out => stream_error.clone().map(Verdict::Retry),
            _ => None,
        };
        let verdict = harness_verdict.unwrap_or_else(|| {
            attempt_verdict(
                &facts,
                supervision.filter(|_| supervise_failures),
                resumable(&resolved_session),
            )
        });
        let verdict = question_verdict(
            emitter,
            &task.id,
            verdict,
            resumable(&resolved_session),
            supervision.is_some_and(|s| s.unattended),
        );
        // The operator's stop overrides whatever the truncated stream looked
        // like — a stopped attempt is never a failure and never retried.
        let verdict = if out.stopped {
            Verdict::Stopped
        } else {
            verdict
        };
        // Review (minor): when the JSONL stream also broke at the moment the
        // timeout fired, only the timeout reached the operator — the truncated
        // stream was visible nowhere but in stdout.log. Keep the timeout as the
        // head (its exact prefix is a stable contract: watchdog retries grep
        // it) and append the stream reason, so the attempt names both causes.
        let fail_reason = if out.stopped {
            Some(
                if out.shutdown {
                    "interrupted by zori shutdown"
                } else {
                    "stopped by operator"
                }
                .to_string(),
            )
        } else if out.timed_out {
            let mut reason = format!(
                "TIMED OUT after {}s (killed with its process group)",
                out.timeout.as_secs()
            );
            if let Some(se) = &stream_error {
                reason.push_str(&format!("; stream also failed: {se}"));
            }
            Some(reason)
        } else if !facts.success && stream_error.is_none() {
            Some(
                out.exit_code
                    .map(|c| format!("exited with code {c}"))
                    .unwrap_or_else(|| "killed by signal (no exit code)".into()),
            )
        } else {
            verdict_failure(&verdict)
        };
        // The verdict is known: release the leader's pid, and end any helper
        // that a failed or stopped attempt would otherwise leave running.
        out.finish_group(stop.is_fired() || fail_reason.is_some())
            .context("reaping the exited harness")?;
        let status = attempt_status(&verdict, fail_reason.is_some(), supervision);
        let stderr_final = if out.timed_out {
            let mut head = format!("TIMED OUT after {}s", out.timeout.as_secs());
            if let Some(se) = &stream_error {
                head.push_str(&format!(" (stream also failed: {se})"));
            }
            format!("{head}\n{}", out.stderr)
        } else if let Some(reason) = &fail_reason {
            format!("{reason}\n{}", out.stderr)
        } else if let Some(warning) = &accepted_warning {
            format!("{warning}\n{}", out.stderr)
        } else {
            out.stderr.clone()
        };

        let stderr_final = paths::workspace_stderr(stderr_final, fallback.as_deref());
        let unattended_asks =
            unattended_asks(supervision, &verdict, facts.reply).saturating_add(acp_unattended_asks);
        // Persist the full captured text, including on timeout:
        // one directory per attempt under the task's subtree, plus the
        // manifest record with the session handle a fork would need to resume.
        // Artifacts go down BEFORE the terminal status flips: a node reporting
        // Done/Failed while its meta.json is still missing lets a consumer that
        // wakes on the status read a half-written attempt dir (caught as a
        // rare flake on the macos-15-intel release runner, where the rerun
        // test's meta read raced the atomic rename).
        let _ = tokio::fs::write(attempt_dir.join("out.txt"), &agent_reply).await;
        let _ = tokio::fs::write(attempt_dir.join("err.txt"), &stderr_final).await;
        if (fail_reason.is_some() || accepted_warning.is_some())
            && matches!(
                conn.id.as_str(),
                "codex" | "opencode" | "claude" | "pi" | "qwen" | "agy"
            )
        {
            let _ = tokio::fs::write(attempt_dir.join("stdout.log"), &out.stdout).await;
        }
        let captured = paths::capture(checkout, &attempt_dir).await;
        let session = resolved_session.clone().or_else(|| {
            emitter
                .persistence_snapshot()
                .nodes
                .get(&task.id)
                .and_then(|n| n.session.clone())
        });
        let ended_at = now_secs();
        self.persist_attempt(
            task,
            &nonce,
            &attempt_dir,
            AttemptMeta {
                harness: conn.id.clone(),
                model: task.model.clone(),
                argv: sp.argv,
                env_keys,
                status: status.label().to_string(),
                exit_code: out.exit_code,
                started_at: out.started_at,
                ended_at: Some(ended_at),
                cwd: Some(cwd),
                prompt_sha256: artifacts::sha256_hex(prompt.as_bytes()),
                details: artifacts::AttemptDetails {
                    queued_at,
                    verdict: Some(verdict_label(&verdict).into()),
                    process: out.process,
                    ..Default::default()
                },
                runtime: Some(artifacts::AttemptRuntime::current()),
            },
            fail_reason,
            Some(&agent_reply),
            session,
        );
        let _ = emitter.mutate_node_detail(&task.id, |n| {
            if resolved_session.is_some() {
                n.session = resolved_session.clone();
            }
            if streamed_turn {
                n.replace_last_agent_turn(agent_reply.clone());
            } else {
                n.push_turn(Role::Agent, agent_reply.clone());
            }
            if let Some(warning) = &accepted_warning {
                n.push_turn(
                    Role::System,
                    format!("[watchdog] Final answer accepted. OpenCode reported after the step finished: {warning}"),
                );
            }
            n.replace_output(agent_reply.clone());
            n.replace_stderr(stderr_final.clone());
            n.exit_code = out.exit_code;
            let metrics = n.metrics_mut();
            metrics.retries += u32::from(is_retry);
            metrics.asks = metrics.asks.saturating_add(unattended_asks);
            metrics.timeouts += u32::from(out.timed_out);
            metrics.record_usage(
                if conn.acp {
                    "acp"
                } else if conn.id == "codex" {
                    "codex"
                } else {
                    "best-effort"
                },
                usage.tokens,
                usage.cost_usd,
            );
            commit_attempt(n, status, &verdict, ended_at);
            n.progress.bytes = out.stdout.len();
            n.progress.activity_events = None;
        });
        Ok((verdict, status, captured?))
    }

    #[allow(clippy::too_many_arguments)]
    fn persist_attempt(
        &self,
        task: &Task,
        nonce: &str,
        attempt_dir: &Path,
        meta: AttemptMeta,
        error: Option<String>,
        reply: Option<&str>,
        session: Option<SessionRef>,
    ) {
        if let Err(e) = artifacts::write_meta(attempt_dir, &meta) {
            eprintln!(
                "warning: writing attempt metadata at {}: {e:#}",
                attempt_dir.display()
            );
        }
        self.art.manifest.record_attempt(
            &task.id,
            &meta.harness,
            task.model.clone(),
            task.optional,
            &task.depends_on,
            nonce,
            AttemptRecord {
                status: meta.status,
                error,
                exit_code: meta.exit_code,
                started_at: meta.started_at,
                ended_at: meta.ended_at,
                cwd: meta.cwd,
                session,
                out: reply.map(|text| OutFile {
                    path: self.art.dirs.relative(&attempt_dir.join("out.txt")),
                    sha256: artifacts::sha256_hex(text.as_bytes()),
                    bytes: text.len(),
                }),
                details: meta.details,
            },
        );
    }
}

fn workspace_error_verdict(error: &anyhow::Error) -> &'static str {
    if error.is::<paths::PatchConflict>() {
        "patch-conflict"
    } else {
        "driver-error"
    }
}

fn unattended_asks(supervision: Option<&Settings>, verdict: &Verdict, reply: &str) -> u32 {
    if !supervision.is_some_and(|settings| settings.ask && settings.unattended) {
        return 0;
    }
    let mut fence = None;
    let count = reply
        .lines()
        .filter_map(|line| crate::watchdog::protocol_line(line, &mut fence))
        .filter_map(crate::watchdog::question_line)
        .count();
    u32::try_from(count)
        .unwrap_or(u32::MAX)
        .max(u32::from(matches!(verdict, Verdict::Ask(_))))
}

fn attempt_status(verdict: &Verdict, failed: bool, settings: Option<&Settings>) -> TaskStatus {
    match verdict {
        Verdict::Stopped => TaskStatus::Stopped,
        Verdict::Ask(_) if settings.is_some_and(|s| !s.unattended) => TaskStatus::Waiting,
        _ if failed => TaskStatus::Failed,
        _ => TaskStatus::Done,
    }
}

fn commit_attempt(
    node: &mut crate::state::TaskNode,
    status: TaskStatus,
    verdict: &Verdict,
    ended_at: u64,
) {
    node.metrics_mut().verdict = Some(verdict_label(verdict).into());
    let attempt = node.attempts.last_mut().expect("started attempt");
    attempt.ended_at = Some(ended_at);
    attempt.status = Some(status.label().to_string());
    attempt.verdict = Some(verdict_label(verdict).into());
    if status == TaskStatus::Waiting {
        node.ask = node
            .questions
            .iter()
            .find(|q| !q.closed && q.answer.is_none())
            .map(|q| format!("ASK: {}", q.text));
        if node.ask.is_some() {
            node.status = TaskStatus::Waiting;
        } else {
            attempt.waiting_ended_at = Some(ended_at);
        }
    } else {
        node.ask = None;
        for q in &mut node.questions {
            q.closed = true;
        }
    }
}
