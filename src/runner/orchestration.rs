//! Dynamic orchestration mutations: narrow agent-initiated spawn/review
//! operations, operator confirmation actions, downstream holds, and feedback
//! iteration chains. All graph transformations happen under the run's
//! `admission` lock and are validated as one acyclic graph before commit.

use std::collections::{BTreeSet, HashSet};

use super::graph::valid_id;
use super::run::upstream_ids;
use super::*;
use crate::state::{
    PendingAction, PendingActionKind, PendingActionStatus, ReviewFinding, ReviewVerdict, TaskNode,
    VerdictKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrchestrationCaller<'a> {
    Agent { node_id: &'a str },
    Operator,
}

impl<'a> OrchestrationCaller<'a> {
    pub(crate) fn is_agent(self) -> bool {
        matches!(self, Self::Agent { .. })
    }

    pub(crate) fn node_id(self) -> Option<&'a str> {
        match self {
            Self::Agent { node_id } => Some(node_id),
            Self::Operator => None,
        }
    }
}

/// A refused orchestration mutation. The kind is decided where the refusal is
/// raised, so the HTTP layer never has to infer a status from message wording.
#[derive(Debug, Clone)]
pub(crate) enum OrchestrationError {
    Invalid(String),
    Forbidden(String),
    Conflict(String),
    Persistence(String),
}

impl OrchestrationError {
    pub(crate) fn conflicting(message: impl Into<String>) -> Self {
        Self::Conflict(message.into())
    }
}

impl std::fmt::Display for OrchestrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message)
            | Self::Conflict(message)
            | Self::Forbidden(message)
            | Self::Persistence(message) => f.write_str(message),
        }
    }
}

impl From<String> for OrchestrationError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SpawnOutcome {
    pub node_ids: Vec<String>,
    pub depth: u32,
    pub held_downstream: Vec<String>,
    pub added: Vec<String>,
    pub action: Option<PendingAction>,
}

#[derive(Debug, Clone)]
pub(crate) struct VerdictOutcome {
    pub verdict: ReviewVerdict,
    pub spawned_nodes: Vec<String>,
    pub held_downstream: Vec<String>,
    pub added: Vec<String>,
    pub action: Option<PendingAction>,
    pub escalated: bool,
    pub escalation_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ActionOutcome {
    pub action: PendingAction,
    pub added: Vec<String>,
}

pub(super) enum ReviewGate {
    None,
    Nudge(ExecMode),
    Escalated,
}

fn reviewer_chain_base(id: &str) -> &str {
    match id.rfind("-v") {
        Some(pos) if id[pos + 2..].chars().all(|c| c.is_ascii_digit()) && pos + 2 < id.len() => {
            &id[..pos]
        }
        _ => id,
    }
}

fn unique_node_id(taken: &HashSet<String>, base: &str) -> String {
    if !taken.contains(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken.contains(id))
        .expect("finite graph")
}

pub(super) fn next_action_id(actions: &[PendingAction]) -> String {
    let max = actions
        .iter()
        .filter_map(|a| a.id.strip_prefix("act-"))
        .filter_map(|n| n.parse::<u32>().ok())
        .max()
        .unwrap_or(0);
    format!("act-{}", max + 1)
}

fn timeout_exceeded(
    snap: &crate::state::RunState,
    orch: &crate::config::ResolvedOrchestration,
) -> bool {
    orch.timeout_minutes.is_some_and(|minutes| {
        now_secs().saturating_sub(snap.created_at) >= minutes.saturating_mul(60)
    })
}

fn can_rewire(node: &TaskNode) -> bool {
    node.status == TaskStatus::Pending
        || (node.status == TaskStatus::Stale && node.recovered_at.is_some())
}

fn node_is_active_or_pending(status: TaskStatus) -> bool {
    status.is_active() || status == TaskStatus::Pending
}

/// Check reachability in the candidate graph, including uncommitted review edges.
fn depends_on(graph: &BTreeMap<String, Task>, id: &str, ancestor: &str) -> bool {
    let mut pending = vec![id];
    let mut seen = HashSet::new();
    while let Some(node) = pending.pop() {
        if seen.insert(node) {
            for dep in &graph[node].depends_on {
                if dep == ancestor {
                    return true;
                }
                pending.push(dep);
            }
        }
    }
    false
}

struct SpawnGraph {
    before: BTreeMap<String, Task>,
    graph: BTreeMap<String, Task>,
    ids: Vec<String>,
    levels: Vec<Vec<String>>,
    depth: u32,
    held: Vec<String>,
}

fn unresolved_verdict_action(snap: &crate::state::RunState, verdict: &ReviewVerdict) -> bool {
    verdict
        .pending_action_id
        .as_ref()
        .and_then(|id| snap.pending_actions.iter().find(|a| &a.id == id))
        .is_some_and(|action| {
            action.is_pending()
                || (action.status == PendingActionStatus::Approved
                    && action.resolution.as_deref() == Some("spawn_extra_round"))
        })
}

fn format_findings(
    reviewer: &str,
    round: u32,
    verdict: &ReviewVerdict,
    next_task: Option<&str>,
) -> String {
    let mut out = format!("# Review feedback from {reviewer} (round {round})\n\n");
    if let Some(summary) = verdict.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(summary.trim());
        out.push_str("\n\n");
    }
    if !verdict.findings.is_empty() {
        out.push_str("Findings to fix:\n");
        for finding in &verdict.findings {
            let location = match (&finding.file, finding.line) {
                (Some(file), Some(line)) => format!(" {file}:{line}"),
                (Some(file), None) => format!(" {file}"),
                _ => String::new(),
            };
            out.push_str(&format!(
                "- [{}]{} — {}\n",
                finding.severity.as_str().to_uppercase(),
                location,
                finding.message.trim()
            ));
        }
        out.push('\n');
    }
    if let Some(next) = next_task.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str("# Additional reviewer instruction\n");
        out.push_str(next);
        out.push_str("\n\n");
    }
    out.push_str(
        "Fix every blocker/high/medium finding you agree with, run the relevant checks, and report exactly what changed. Work only in the current workspace; it already contains the previous iteration's patch.",
    );
    out
}

fn format_rereview_prompt(target: &str, verdict: &ReviewVerdict) -> String {
    let mut out = format!(
        "Re-review `{target}` after the author addressed your round {} feedback.\n\n",
        verdict.round
    );
    if let Some(summary) = verdict.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str("Previous summary:\n");
        out.push_str(summary.trim());
        out.push_str("\n\n");
    }
    if !verdict.findings.is_empty() {
        out.push_str("Previous findings:\n");
        for finding in &verdict.findings {
            let location = match (&finding.file, finding.line) {
                (Some(file), Some(line)) => format!(" {file}:{line}"),
                (Some(file), None) => format!(" {file}"),
                _ => String::new(),
            };
            out.push_str(&format!(
                "- [{}]{} — {}\n",
                finding.severity.as_str().to_uppercase(),
                location,
                finding.message.trim()
            ));
        }
        out.push('\n');
    }
    out.push_str(
        "Inspect the new iteration and submit exactly one structured verdict with `zori verdict approve` or `zori verdict request-changes` (or `zori verdict blocked` if the branch cannot proceed).",
    );
    out
}

fn downstream_to_hold(
    snap: &crate::state::RunState,
    reviewer: &str,
    target: Option<&str>,
    exclude: &[String],
) -> Vec<String> {
    let mut held: Vec<String> = snap
        .nodes
        .values()
        .filter(|n| {
            can_rewire(n)
                && n.id != reviewer
                && !exclude.iter().any(|x| x == &n.id)
                && (n.depends_on.iter().any(|d| d == reviewer)
                    || (n.reviews.is_none()
                        && target.is_some_and(|t| n.depends_on.iter().any(|d| d == t))))
        })
        .map(|n| n.id.clone())
        .collect();
    held.sort();
    held.dedup();
    held
}

fn rewire_feedback_downstream(
    graph: &mut BTreeMap<String, Task>,
    snap: &crate::state::RunState,
    held: &[String],
    old_reviewer: &str,
    new_reviewer: &str,
    old_target: &str,
    new_target: &str,
) {
    for id in held {
        let Some(task) = graph.get_mut(id) else {
            continue;
        };
        if snap.nodes.get(id).is_some_and(|n| !can_rewire(n)) {
            continue;
        }
        let references_old_target = task.reviews.as_deref() == Some(old_target)
            || task.in_field.contains(&format!("${{steps.{old_target}."))
            || task
                .out
                .as_deref()
                .is_some_and(|out| out.contains(&format!("${{steps.{old_target}.")));
        let mut deps = Vec::new();
        for dep in &task.depends_on {
            if dep == old_reviewer {
                // A downstream formal reviewer retains its declared target
                // even when a new iteration becomes its scheduling gate.
                if task.reviews.as_ref() == Some(dep) && !deps.contains(dep) {
                    deps.push(dep.clone());
                }
                if !deps.iter().any(|d| d == new_reviewer) {
                    deps.push(new_reviewer.to_string());
                }
            } else if dep == old_target && !references_old_target {
                if !deps.iter().any(|d| d == new_target) {
                    deps.push(new_target.to_string());
                }
            } else if !deps.iter().any(|d| d == dep) {
                deps.push(dep.clone());
            }
        }
        if references_old_target
            && task.depends_on.iter().any(|d| d == old_target)
            && !deps.iter().any(|d| d == new_target)
        {
            deps.push(new_target.to_string());
        }
        // A node selected as review-held must remain behind the NEXT review
        // even when the original graph only wired it behind the target (for
        // example a static reviewer edge parallel to the downstream edge).
        // Otherwise it could start after the rework but before re-review.
        if !deps.iter().any(|d| d == new_reviewer) {
            deps.push(new_reviewer.to_string());
        }
        task.depends_on = deps;
    }
}

impl TrackedRun {
    pub(crate) fn resolved_orchestration(&self) -> crate::config::ResolvedOrchestration {
        crate::config::ResolvedOrchestration::from_flow(&self.flow)
    }

    fn validate_graph_mutation(
        &self,
        snap: &crate::state::RunState,
        before: &BTreeMap<String, Task>,
        graph: &BTreeMap<String, Task>,
        added: &[String],
    ) -> std::result::Result<Vec<Vec<String>>, OrchestrationError> {
        for id in added {
            let task = &graph[id];
            if !valid_id(&task.id) {
                return Err(OrchestrationError::from(format!(
                    "node id '{}' must be letters, digits, '-', '_' or '.'",
                    task.id
                )));
            }
        }
        super::graph::validate_added_relations(graph, added)?;
        for (id, task) in graph {
            if task.depends_on.iter().any(|d| !graph.contains_key(d)) {
                return Err(OrchestrationError::from(format!(
                    "node '{id}' depends on a node that does not exist"
                )));
            }
            if before
                .get(id)
                .is_some_and(|b| b.depends_on != task.depends_on)
                && !added.iter().any(|a| a == id)
                && snap.nodes.get(id).is_some_and(|n| !can_rewire(n))
            {
                return Err(OrchestrationError::conflicting(format!(
                    "node '{id}' is already executing or terminal — only pending or restart-stale downstream nodes can be rewired"
                )));
            }
        }
        let pairs: Vec<(String, Vec<String>)> = graph
            .values()
            .map(|t| (t.id.clone(), t.depends_on.clone()))
            .collect();
        Ok(build_plan(&pairs).map_err(|e| format!("{e}"))?.levels)
    }

    /// Validate and commit a graph mutation when the caller already holds the
    /// admission lock. Returns `(added node ids, rewired existing node ids)`.
    fn commit_graph_mutation_locked<F>(
        &self,
        emitter: &Emitter,
        added_tasks: Vec<Task>,
        runtime_meta: HashMap<String, graph::NodeRuntimeMeta>,
        mutate: F,
    ) -> std::result::Result<(Vec<String>, Vec<String>), OrchestrationError>
    where
        F: FnOnce(&mut BTreeMap<String, Task>),
    {
        let snap = emitter.persistence_snapshot();
        let mut graph: BTreeMap<String, Task> = self
            .tasks()
            .into_iter()
            .map(|t| (t.id.clone(), t))
            .collect();
        let before = graph.clone();
        let mut added = Vec::new();
        for mut task in added_tasks {
            task.id = task.id.trim().to_string();
            if graph.contains_key(&task.id) || snap.nodes.contains_key(&task.id) {
                return Err(OrchestrationError::conflicting(format!(
                    "a node named '{}' already exists",
                    task.id
                )));
            }
            let conn = connectors::resolve(&task.harness, self.flow.harnesses.get(&task.harness))
                .map_err(|e| format!("node '{}': {e:#}", task.id))?;
            if task.model.is_some() && !conn.supports_model {
                return Err(OrchestrationError::from(format!(
                    "node '{}': harness '{}' cannot set a model per run",
                    task.id, task.harness
                )));
            }
            added.push(task.id.clone());
            graph.insert(task.id.clone(), task);
        }
        mutate(&mut graph);
        let levels = self.validate_graph_mutation(&snap, &before, &graph, &added)?;
        let rewired = self.commit_graph_changes(
            emitter,
            &before,
            &graph,
            &added,
            &[],
            levels,
            &runtime_meta,
            |_| {},
        );
        Ok((added, rewired))
    }

    fn pending_action_node_budget(snap: &crate::state::RunState) -> usize {
        snap.pending_actions
            .iter()
            .filter(|a| a.is_pending())
            .map(|a| a.proposed_tasks().len())
            .sum()
    }

    /// Dynamic nodes in an orchestrated run need the teamwork protocol even
    /// when the boot task did not ask for it explicitly: spawn/verdict
    /// instructions are part of the contract they are expected to follow.
    fn attach_orchestration_skill(&self, task: &mut Task) {
        if self.resolved_orchestration().mode == crate::config::OrchestrationMode::Manual
            || self.flow.skills.iter().any(|s| s == "zori-team")
            || task
                .skills
                .iter()
                .any(|s| s == "zori-team" || s == "zori-subplanner")
        {
            return;
        }
        task.skills.push("zori-team".to_string());
    }

    fn check_spawn_guardrails(
        &self,
        snap: &crate::state::RunState,
        orch: &crate::config::ResolvedOrchestration,
        depth: u32,
        additional_nodes: usize,
    ) -> std::result::Result<(), OrchestrationError> {
        if depth > orch.max_depth {
            return Err(OrchestrationError::conflicting(format!(
                "orchestration depth limit reached: depth {depth} exceeds max_depth {}",
                orch.max_depth
            )));
        }
        let projected =
            snap.nodes.len() + Self::pending_action_node_budget(snap) + additional_nodes;
        if projected > orch.max_nodes {
            return Err(OrchestrationError::conflicting(format!(
                "orchestration node limit reached: {projected} would exceed max_nodes {}",
                orch.max_nodes
            )));
        }
        if timeout_exceeded(snap, orch) {
            return Err(OrchestrationError::conflicting(
                "orchestration timeout budget exhausted".to_string(),
            ));
        }
        Ok(())
    }

    fn graph_now(&self) -> BTreeMap<String, Task> {
        self.tasks()
            .into_iter()
            .map(|t| (t.id.clone(), t))
            .collect()
    }

    fn auto_position(
        &self,
        graph: &BTreeMap<String, Task>,
        task: &Task,
    ) -> Option<crate::config::TaskPos> {
        const STEP_X: f64 = 300.0;
        const STEP_Y: f64 = 160.0;
        let parents: Vec<_> = task
            .depends_on
            .iter()
            .filter_map(|id| graph.get(id).and_then(|t| t.pos))
            .collect();
        let (base_x, base_y) = if parents.is_empty() {
            (120.0, 120.0)
        } else {
            (
                parents.iter().map(|p| p.x).fold(f64::MIN, f64::max) + STEP_X,
                parents.iter().map(|p| p.y).sum::<f64>() / parents.len() as f64,
            )
        };
        let mut pos = crate::config::TaskPos {
            x: base_x,
            y: base_y,
        };
        for _ in 0..=graph.len() {
            let collision = graph.values().any(|t| {
                t.pos
                    .is_some_and(|p| (p.x - pos.x).abs() < 1.0 && (p.y - pos.y).abs() < 1.0)
            });
            if !collision {
                return Some(pos);
            }
            pos.y += STEP_Y;
        }
        Some(pos)
    }

    pub(crate) fn orchestrated_spawn(
        &self,
        emitter: &Emitter,
        caller: OrchestrationCaller<'_>,
        task: Task,
        reason: Option<String>,
    ) -> Result<SpawnOutcome, OrchestrationError> {
        self.spawn_tasks(emitter, caller, vec![task], reason, false)
    }

    pub(crate) fn orchestrated_spawn_batch(
        &self,
        emitter: &Emitter,
        caller: OrchestrationCaller<'_>,
        tasks: Vec<Task>,
        reason: Option<String>,
    ) -> Result<SpawnOutcome, OrchestrationError> {
        self.spawn_tasks(emitter, caller, tasks, reason, true)
    }

    fn spawn_tasks(
        &self,
        emitter: &Emitter,
        caller: OrchestrationCaller<'_>,
        mut tasks: Vec<Task>,
        reason: Option<String>,
        batch: bool,
    ) -> Result<SpawnOutcome, OrchestrationError> {
        // Read the Fleet from disk *before* taking the admission lock: the husky
        // presets only fill in task fields (harness/model/etc.), so loading them
        // outside the lock keeps a synchronous file read off the hot admission
        // path. When no task names a husky, skip the read entirely.
        let husky_presets = if tasks.iter().any(|t| t.husky.is_some()) {
            Some(crate::husky::effective(crate::fleet::load_all().huskies))
        } else {
            None
        };
        let _admission = self.lock_graph();
        let snap = emitter.persistence_snapshot();
        let orch = self.resolved_orchestration();
        if caller.is_agent() && orch.mode == crate::config::OrchestrationMode::Manual {
            return Err(OrchestrationError::Forbidden(
                "orchestration mode is manual".into(),
            ));
        }
        tasks = self.expand_spawn_huskies(caller, tasks, husky_presets)?;
        let caller_mode = caller
            .node_id()
            .and_then(|id| self.task(id))
            .map(|t| self.spawn_permission(&t));
        for task in &mut tasks {
            task.spawned_by = caller.node_id().map(str::to_owned);
            for reference in task.depends_on.iter_mut().chain(&mut task.reviews) {
                if reference == "self" {
                    *reference = caller
                        .node_id()
                        .ok_or_else(|| {
                            "the 'self' alias is only available to an agent caller".to_string()
                        })?
                        .to_owned();
                }
            }
            let mut seen = HashSet::new();
            task.depends_on.retain(|dep| seen.insert(dep.clone()));
            self.attach_orchestration_skill(task);
            // A missing mode can inherit bypass from either the harness or flow.
            if let Some(ceiling) = caller_mode {
                if task.permission_mode.is_none()
                    && self.spawn_permission(task).privilege_rank() > ceiling.privilege_rank()
                {
                    task.permission_mode = Some(ceiling);
                }
            }
        }
        let plan = self.plan_spawn(&snap, caller, &tasks)?;
        let depth = plan.depth;
        let node_ids = plan.ids.clone();
        let held_downstream = plan.held.clone();
        let mut action = None;
        let mut added = Vec::new();
        if caller.is_agent() && orch.mode == crate::config::OrchestrationMode::Assisted {
            let payload = if batch {
                PendingActionKind::SpawnBatch {
                    tasks,
                    depth,
                    held_downstream: plan.held,
                }
            } else {
                let task = tasks.pop().expect("single-node proposal");
                PendingActionKind::Spawn {
                    review_round: u32::from(task.reviews.is_some()),
                    task: Box::new(task),
                    depth,
                    held_downstream: plan.held,
                }
            };
            let pending = PendingAction {
                id: next_action_id(&snap.pending_actions),
                status: PendingActionStatus::Pending,
                requested_by: caller.node_id().expect("assisted agent").to_owned(),
                reason,
                created_at: now_secs(),
                resolved_at: None,
                resolution: None,
                payload,
            };
            emitter.mutate_control(|st| st.pending_actions.push(pending.clone()));
            action = Some(pending);
        } else {
            added = self.commit_spawn(emitter, plan, None)?;
        }
        Ok(SpawnOutcome {
            node_ids,
            depth,
            held_downstream,
            added,
            action,
        })
    }

    fn expand_spawn_huskies(
        &self,
        caller: OrchestrationCaller<'_>,
        tasks: Vec<Task>,
        presets: Option<crate::husky::Table>,
    ) -> Result<Vec<Task>, OrchestrationError> {
        // `presets` is None when no task names a husky (the Fleet was never read);
        // in that case husky expansion is a no-op.
        let Some(presets) = presets else {
            return Ok(tasks);
        };
        let mut flow = self.flow.clone();
        flow.tasks = tasks;
        crate::husky::expand_with(&mut flow, &presets).map_err(|errors| errors.join("; "))?;
        if caller.is_agent() {
            for task in &flow.tasks {
                let Some(name) = &task.husky else { continue };
                let preset = &presets[name];
                for (field, fixed, expanded) in [
                    (
                        "harness",
                        preset.harness.as_deref(),
                        Some(task.harness.as_str()),
                    ),
                    ("model", preset.model.as_deref(), task.model.as_deref()),
                ] {
                    if let Some(value) = fixed.filter(|_| fixed != expanded) {
                        return Err(OrchestrationError::Forbidden(format!(
                            "husky '{name}' fixes {field} '{value}'; overriding it is forbidden"
                        )));
                    }
                }
            }
        }
        Ok(flow.tasks)
    }

    fn spawn_permission(&self, task: &Task) -> crate::config::PermissionMode {
        effective_permission_mode(&self.flow, task).unwrap_or(crate::config::PermissionMode::Bypass)
    }

    fn validate_spawn_task(
        &self,
        task: &Task,
        parent: Option<&Task>,
        orch: &crate::config::ResolvedOrchestration,
    ) -> Result<(), OrchestrationError> {
        if let Some(parent) = parent {
            if !orch.allowed_huskies.is_empty()
                && !task
                    .husky
                    .as_ref()
                    .is_some_and(|h| orch.allowed_huskies.contains(h))
            {
                return Err(OrchestrationError::Forbidden(format!(
                    "node '{}': spawn requires a husky in orchestration.allowed_huskies",
                    task.id
                )));
            }
            let ceiling = self.spawn_permission(parent);
            let requested = self.spawn_permission(task);
            if requested.privilege_rank() > ceiling.privilege_rank() {
                return Err(OrchestrationError::Forbidden(format!(
                    "spawn cannot escalate permission_mode from {} to {}",
                    ceiling.as_str(),
                    requested.as_str()
                )));
            }
        }
        if task.in_field.trim().is_empty() {
            return Err(format!("node '{}': spawn task text is empty", task.id).into());
        }
        if task.continues.is_some() {
            return Err("continues is reserved for system-generated iterations"
                .to_string()
                .into());
        }
        let conn =
            connector_for(&self.flow, task).map_err(|e| format!("node '{}': {e:#}", task.id))?;
        if !(conn.is_agent || conn.id == "echo") {
            return Err(OrchestrationError::Forbidden(format!(
                "harness '{}' is not an agent harness",
                conn.id
            )));
        }
        if task.model.as_deref().is_some_and(|s| s.trim().is_empty()) {
            return Err(format!("node '{}': model must not be empty", task.id).into());
        }
        connectors::plan_with_mode(
            &conn,
            task,
            "",
            None,
            effective_permission_mode(&self.flow, task),
        )
        .map_err(|e| format!("node '{}': {e:#}", task.id))?;
        skill_block(&self.flow, task).map_err(|e| format!("node '{}': {e:#}", task.id))?;
        Ok(())
    }

    /// Plan the complete mutation on a private graph. Approval calls this again
    /// with the stored, expanded tasks and its own reservation removed.
    fn plan_spawn(
        &self,
        snap: &crate::state::RunState,
        caller: OrchestrationCaller<'_>,
        tasks: &[Task],
    ) -> Result<SpawnGraph, OrchestrationError> {
        if tasks.is_empty() {
            return Err("spawn requires at least one task".to_string().into());
        }
        let orch = self.resolved_orchestration();
        let before = self.graph_now();
        let mut graph = before.clone();
        let parent = caller
            .node_id()
            .map(|id| {
                before
                    .get(id)
                    .zip(snap.nodes.get(id))
                    .ok_or_else(|| format!("calling node '{id}' does not exist"))
            })
            .transpose()?;
        let depth = match parent {
            Some((_, node)) => node.depth + 1,
            None => tasks
                .iter()
                .flat_map(|t| &t.depends_on)
                .filter_map(|dep| snap.nodes.get(dep))
                .map(|n| n.depth + 1)
                .max()
                .unwrap_or(0),
        };
        self.check_spawn_guardrails(snap, &orch, depth, tasks.len())?;
        let reserved: Vec<_> = snap
            .pending_actions
            .iter()
            .filter(|a| a.is_pending())
            .flat_map(PendingAction::proposed_tasks)
            .collect();
        let mut active_targets: HashSet<_> = snap
            .nodes
            .values()
            .filter(|n| node_is_active_or_pending(n.status))
            .filter_map(|n| n.reviews.as_deref())
            .chain(reserved.iter().filter_map(|t| t.reviews.as_deref()))
            .collect();
        let mut ids = Vec::with_capacity(tasks.len());
        for task in tasks {
            // 'self' is a reserved alias for the caller (see self-resolution above),
            // so a node literally named 'self' could never be referenced by that
            // alias and would shadow it. Reject it here, the single admission path.
            if task.id == "self" {
                return Err(OrchestrationError::Forbidden(
                    "a spawned node may not be named 'self'; it is reserved for the caller alias"
                        .into(),
                ));
            }
            if graph.contains_key(&task.id)
                || snap.nodes.contains_key(&task.id)
                || reserved.iter().any(|t| t.id == task.id)
            {
                return Err(OrchestrationError::conflicting(format!(
                    "a node named '{}' already exists or is pending",
                    task.id
                )));
            }
            if let Some(target) = &task.reviews {
                if !active_targets.insert(target) {
                    return Err(OrchestrationError::conflicting(format!(
                        "an active reviewer for '{target}' already exists"
                    )));
                }
            }
            self.validate_spawn_task(task, parent.map(|(t, _)| t), &orch)?;
            graph.insert(task.id.clone(), task.clone());
            ids.push(task.id.clone());
        }
        let levels = self.validate_graph_mutation(snap, &before, &graph, &ids)?;
        let held = Self::wire_spawn_reviews(snap, &before, &mut graph, tasks, &levels)?;
        let levels = self.validate_graph_mutation(snap, &before, &graph, &ids)?;
        for id in levels
            .iter()
            .flatten()
            .filter(|id| !before.contains_key(*id))
        {
            let pos = self.auto_position(&graph, &graph[id]);
            graph.get_mut(id).unwrap().pos = pos;
        }
        Ok(SpawnGraph {
            before,
            graph,
            ids,
            levels,
            depth,
            held,
        })
    }

    fn wire_spawn_reviews(
        snap: &crate::state::RunState,
        before: &BTreeMap<String, Task>,
        graph: &mut BTreeMap<String, Task>,
        tasks: &[Task],
        levels: &[Vec<String>],
    ) -> Result<Vec<String>, OrchestrationError> {
        let mut held = BTreeSet::new();
        let pending_verdicts: HashSet<_> = snap
            .pending_actions
            .iter()
            .filter(|a| a.is_pending())
            .filter_map(|a| match &a.payload {
                PendingActionKind::FeedbackIteration { reviewer, .. }
                | PendingActionKind::ReviewEscalation { reviewer, .. } => Some(reviewer),
                _ => None,
            })
            .collect();
        let existing_reviewers = before.values().filter(|t| {
            t.reviews.is_some()
                && (pending_verdicts.contains(&t.id)
                    || snap
                        .nodes
                        .get(&t.id)
                        .is_some_and(|n| node_is_active_or_pending(n.status)))
        });
        let reviewers: Vec<_> = tasks
            .iter()
            .chain(existing_reviewers)
            .filter_map(|t| t.reviews.as_ref().map(|target| (&t.id, target)))
            .collect();
        // Adding one review gate can create consumers of another review target
        // (a reviewer may itself be reviewed). Close those edges regardless of
        // the order of entries in the file. Each pass adds edges or terminates.
        loop {
            let mut changed = false;
            for &(reviewer, target) in &reviewers {
                for id in levels.iter().flatten() {
                    if let Some(node) = snap.nodes.get(id) {
                        // A committed reviewer already gates its original branch.
                        // Only new reviewers may change existing consumers.
                        if before.contains_key(reviewer)
                            || node.reviews.is_some()
                            || !can_rewire(node)
                        {
                            continue;
                        }
                    }
                    if id == reviewer || !depends_on(graph, id, target) {
                        continue;
                    }
                    if !depends_on(graph, id, reviewer) {
                        if depends_on(graph, reviewer, id) {
                            // The reviewer itself reaches `id`, so rewiring `id`
                            // behind the reviewer would close a cycle. If `id` was
                            // added by this batch it is an *input* to the review
                            // (e.g. implement -> test -> review, where the reviewer
                            // depends on `test`): it must run *before* the reviewer,
                            // so leave it untouched and ungated. Only a pre-existing
                            // committed consumer of the target that the reviewer also
                            // needs is a genuine ordering contradiction.
                            if before.contains_key(id) {
                                return Err(format!("cyclic review dependencies: '{reviewer}' requires downstream node '{id}'").into());
                            }
                            continue;
                        }
                        graph.get_mut(id).unwrap().depends_on.push(reviewer.clone());
                        changed = true;
                    }
                    held.insert(id.clone());
                }
            }
            if !changed {
                break;
            }
        }
        Ok(held.into_iter().collect())
    }

    fn commit_spawn(
        &self,
        emitter: &Emitter,
        plan: SpawnGraph,
        approval: Option<(&str, &str)>,
    ) -> Result<Vec<String>, OrchestrationError> {
        let meta = plan
            .ids
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    graph::NodeRuntimeMeta {
                        depth: plan.depth,
                        iteration: None,
                        review_round: u32::from(plan.graph[id].reviews.is_some()),
                    },
                )
            })
            .collect();
        // Publish the run-owned graph before exposing any nodes or launching drivers.
        // An I/O failure leaves the old graph and the pending decision intact.
        let path = self.out_dir.join("flow.yml");
        let mut flow = self.effective_flow();
        flow.tasks = flow
            .tasks
            .iter()
            .map(|t| plan.graph[&t.id].clone())
            .chain(plan.ids.iter().map(|id| plan.graph[id].clone()))
            .collect();
        let yaml = crate::husky::snapshot_yaml(&flow)
            .map_err(|e| OrchestrationError::Persistence(format!("serializing run flow: {e}")))?;
        artifacts::write_atomic(&path, yaml.as_bytes())
            .map_err(|e| OrchestrationError::Persistence(format!("persisting run flow: {e:#}")))?;
        self.commit_graph_changes(
            emitter,
            &plan.before,
            &plan.graph,
            &plan.ids,
            &[],
            plan.levels,
            &meta,
            |st| {
                st.flow_path = path;
                if let Some((action_id, resolution)) = approval {
                    let action = st
                        .pending_actions
                        .iter_mut()
                        .find(|a| a.id == action_id)
                        .expect("action validated under admission lock");
                    action.status = PendingActionStatus::Approved;
                    action.resolved_at = Some(now_secs());
                    action.resolution = Some(resolution.to_owned());
                }
            },
        );
        Ok(plan.ids)
    }

    /// Submit a structured verdict and, for requested changes, either spawn
    /// the next executor/reviewer iteration or queue/escalate that mutation.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn submit_verdict(
        &self,
        emitter: &Emitter,
        reviewer_id: &str,
        requested_target: Option<&str>,
        kind: VerdictKind,
        summary: Option<String>,
        findings: Vec<ReviewFinding>,
        next_task: Option<String>,
        caller: OrchestrationCaller<'_>,
    ) -> std::result::Result<VerdictOutcome, OrchestrationError> {
        let _admission = self.lock_graph();
        let snap = emitter.persistence_snapshot();
        let orch = self.resolved_orchestration();
        let reviewer_node = snap
            .nodes
            .get(reviewer_id)
            .ok_or_else(|| format!("no node '{reviewer_id}'"))?;
        if reviewer_node.review_verdict.is_some() {
            return Err(OrchestrationError::conflicting(format!(
                "node '{reviewer_id}' has already submitted a verdict"
            )));
        }
        let target = match (reviewer_node.reviews.clone(), requested_target) {
            (Some(expected), Some(given)) if expected != given => {
                return Err(OrchestrationError::from(format!(
                    "node '{reviewer_id}' reviews '{expected}', not '{given}'"
                )))
            }
            (Some(expected), _) => expected,
            (None, Some(given)) => {
                if !reviewer_node.depends_on.iter().any(|d| d == given) {
                    return Err(OrchestrationError::from(format!(
                        "node '{reviewer_id}' cannot review '{given}': target is not one of its dependencies"
                    )));
                }
                given.to_string()
            }
            (None, None) => {
                return Err(OrchestrationError::from(format!(
                    "node '{reviewer_id}' has no formal reviews target; pass one explicitly"
                )))
            }
        };
        let target_node = snap
            .nodes
            .get(&target)
            .ok_or_else(|| format!("no node '{target}'"))?;
        if target_node.status != TaskStatus::Done {
            return Err(OrchestrationError::conflicting(format!(
                "review target '{target}' is {}, not done",
                target_node.status.label()
            )));
        }
        if matches!(kind, VerdictKind::ChangesRequested | VerdictKind::Blocked)
            && findings.is_empty()
            && summary.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            return Err(OrchestrationError::from(
                "changes_requested/blocked requires a non-empty summary or findings".to_string(),
            ));
        }
        let round = reviewer_node.review_round.max(1);
        let mut verdict = ReviewVerdict {
            verdict: kind,
            target: target.clone(),
            summary,
            findings,
            reviewer: reviewer_id.to_string(),
            round,
            ts: now_secs(),
            spawned_nodes: Vec::new(),
            pending_action_id: None,
        };

        if kind == VerdictKind::Approved {
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(reviewer_id) {
                    n.review_verdict = Some(verdict.clone());
                }
            });
            return Ok(VerdictOutcome {
                verdict,
                spawned_nodes: Vec::new(),
                held_downstream: Vec::new(),
                added: Vec::new(),
                action: None,
                escalated: false,
                escalation_reason: None,
            });
        }

        let target_task = self
            .task(&target)
            .ok_or_else(|| format!("no task '{target}'"))?;
        let reviewer_task = self
            .task(reviewer_id)
            .ok_or_else(|| format!("no task '{reviewer_id}'"))?;
        let target_iteration = target_node.iteration.unwrap_or(1);
        let next_iteration = target_iteration.saturating_add(1);
        let graph = self.graph_now();
        let target_base = reviewer_chain_base(&target);
        let reviewer_base = reviewer_chain_base(reviewer_id);
        let preferred_target = format!("{target_base}-v{next_iteration}");
        let preferred_reviewer = format!("{reviewer_base}-v{next_iteration}");
        let mut taken: HashSet<_> = graph
            .keys()
            .cloned()
            .chain(
                snap.pending_actions
                    .iter()
                    .filter(|a| a.is_pending())
                    .flat_map(PendingAction::proposed_tasks)
                    .map(|t| t.id.clone()),
            )
            .collect();
        let new_target_id = unique_node_id(&taken, &preferred_target);
        taken.insert(new_target_id.clone());
        let new_reviewer_id = unique_node_id(&taken, &preferred_reviewer);

        let mut new_target = target_task.clone();
        new_target.id = new_target_id.clone();
        new_target.depends_on = vec![reviewer_id.to_string()];
        new_target.spawned_by = Some(reviewer_id.to_string());
        new_target.continues = Some(target.clone());
        new_target.reviews = None;
        new_target.in_field = format_findings(reviewer_id, round, &verdict, next_task.as_deref());
        new_target.pos = None;

        let mut new_reviewer = reviewer_task.clone();
        new_reviewer.id = new_reviewer_id.clone();
        new_reviewer.depends_on = vec![new_target_id.clone()];
        new_reviewer.spawned_by = Some(reviewer_id.to_string());
        new_reviewer.reviews = Some(new_target_id.clone());
        new_reviewer.continues = Some(reviewer_id.to_string());
        new_reviewer.in_field = format_rereview_prompt(&new_target_id, &verdict);
        new_reviewer.pos = None;
        self.attach_orchestration_skill(&mut new_target);
        self.attach_orchestration_skill(&mut new_reviewer);
        if let Some(pos) = self.auto_position(&graph, &new_target) {
            new_target.pos = Some(pos);
        }
        if let Some(pos) = self.auto_position(&graph, &new_reviewer) {
            new_reviewer.pos = Some(pos);
        }
        let proposed_tasks = vec![new_target.clone(), new_reviewer.clone()];
        let new_ids = vec![new_target_id.clone(), new_reviewer_id.clone()];
        let held = downstream_to_hold(&snap, reviewer_id, Some(&target), &new_ids);

        let mut escalation_reason = if kind == VerdictKind::Blocked {
            Some("reviewer reported blocked".to_string())
        } else if round > orch.max_review_rounds {
            Some(format!(
                "maximum review rounds exhausted (round {round}, max_review_rounds {})",
                orch.max_review_rounds
            ))
        } else {
            None
        };
        if escalation_reason.is_none() {
            let projected =
                snap.nodes.len() + Self::pending_action_node_budget(&snap) + proposed_tasks.len();
            if projected > orch.max_nodes {
                escalation_reason = Some(format!(
                    "orchestration node limit reached: {projected} would exceed max_nodes {}",
                    orch.max_nodes
                ));
            } else if timeout_exceeded(&snap, &orch) {
                escalation_reason = Some("orchestration timeout budget exhausted".to_string());
            }
        }

        let make_runtime_meta = |snap: &crate::state::RunState| {
            let mut meta = HashMap::new();
            let td = snap.nodes.get(&target).map(|n| n.depth).unwrap_or(0);
            let rd = snap.nodes.get(reviewer_id).map(|n| n.depth).unwrap_or(0);
            meta.insert(
                new_target_id.clone(),
                graph::NodeRuntimeMeta {
                    depth: td,
                    iteration: Some(next_iteration),
                    review_round: 0,
                },
            );
            meta.insert(
                new_reviewer_id.clone(),
                graph::NodeRuntimeMeta {
                    depth: rd,
                    iteration: Some(next_iteration),
                    review_round: round + 1,
                },
            );
            if snap
                .nodes
                .get(&target)
                .is_some_and(|n| n.iteration.is_none())
            {
                meta.insert(
                    target.clone(),
                    graph::NodeRuntimeMeta {
                        depth: td,
                        iteration: Some(1),
                        review_round: snap.nodes.get(&target).map(|n| n.review_round).unwrap_or(0),
                    },
                );
            }
            if snap
                .nodes
                .get(reviewer_id)
                .is_some_and(|n| n.iteration.is_none())
            {
                meta.insert(
                    reviewer_id.to_string(),
                    graph::NodeRuntimeMeta {
                        depth: rd,
                        iteration: Some(1),
                        review_round: round,
                    },
                );
            }
            meta
        };

        let assisted_agent =
            caller.is_agent() && orch.mode == crate::config::OrchestrationMode::Assisted;
        if let Some(reason) = escalation_reason.clone() {
            let action = PendingAction {
                id: next_action_id(&snap.pending_actions),
                status: PendingActionStatus::Pending,
                requested_by: reviewer_id.to_string(),
                reason: Some(reason.clone()),
                created_at: now_secs(),
                resolved_at: None,
                resolution: None,
                payload: PendingActionKind::ReviewEscalation {
                    reviewer: reviewer_id.to_string(),
                    target: target.clone(),
                    round,
                    reason,
                    verdict: Some(verdict.clone()),
                    proposed_tasks: proposed_tasks.clone(),
                    held_downstream: held.clone(),
                },
            };
            verdict.pending_action_id = Some(action.id.clone());
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(reviewer_id) {
                    n.review_verdict = Some(verdict.clone());
                }
                st.pending_actions.push(action.clone());
            });
            return Ok(VerdictOutcome {
                verdict,
                spawned_nodes: Vec::new(),
                held_downstream: held,
                added: Vec::new(),
                action: Some(action),
                escalated: true,
                escalation_reason,
            });
        }

        if assisted_agent {
            let action = PendingAction {
                id: next_action_id(&snap.pending_actions),
                status: PendingActionStatus::Pending,
                requested_by: reviewer_id.to_string(),
                reason: None,
                created_at: now_secs(),
                resolved_at: None,
                resolution: None,
                payload: PendingActionKind::FeedbackIteration {
                    reviewer: reviewer_id.to_string(),
                    target: target.clone(),
                    round,
                    verdict: verdict.clone(),
                    tasks: proposed_tasks,
                    held_downstream: held.clone(),
                },
            };
            verdict.pending_action_id = Some(action.id.clone());
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(reviewer_id) {
                    n.review_verdict = Some(verdict.clone());
                }
                st.pending_actions.push(action.clone());
            });
            return Ok(VerdictOutcome {
                verdict,
                spawned_nodes: Vec::new(),
                held_downstream: held,
                added: Vec::new(),
                action: Some(action),
                escalated: false,
                escalation_reason: None,
            });
        }

        let runtime_meta = make_runtime_meta(&snap);
        let old_reviewer = reviewer_id.to_string();
        let old_target = target.clone();
        let new_reviewer_for_rewire = new_reviewer_id.clone();
        let new_target_for_rewire = new_target_id.clone();
        let held_for_rewire = held.clone();
        let snap_for_rewire = snap.clone();
        let (added, _) = self.commit_graph_mutation_locked(
            emitter,
            proposed_tasks,
            runtime_meta,
            move |graph| {
                rewire_feedback_downstream(
                    graph,
                    &snap_for_rewire,
                    &held_for_rewire,
                    &old_reviewer,
                    &new_reviewer_for_rewire,
                    &old_target,
                    &new_target_for_rewire,
                );
            },
        )?;
        verdict.spawned_nodes = added.clone();
        emitter.mutate_control(|st| {
            if let Some(n) = st.nodes.get_mut(reviewer_id) {
                n.review_verdict = Some(verdict.clone());
            }
        });
        Ok(VerdictOutcome {
            verdict,
            spawned_nodes: added.clone(),
            held_downstream: held,
            added,
            action: None,
            escalated: false,
            escalation_reason: None,
        })
    }

    /// Approve a pending operator-confirmation action. Returns the action as
    /// it stood before resolution plus any nodes committed by the approval.
    pub(crate) fn approve_action(
        &self,
        emitter: &Emitter,
        action_id: &str,
        resolution: Option<&str>,
        _note: Option<&str>,
    ) -> std::result::Result<ActionOutcome, OrchestrationError> {
        let _admission = self.lock_graph();
        let mut snap = emitter.persistence_snapshot();
        let index = snap
            .pending_actions
            .iter()
            .position(|a| a.id == action_id)
            .ok_or_else(|| format!("no pending action '{action_id}'"))?;
        let action = snap.pending_actions[index].clone();
        if !action.is_pending() {
            return Err(OrchestrationError::conflicting(format!(
                "action '{action_id}' is already resolved"
            )));
        }
        let mut added = Vec::new();
        match &action.payload {
            PendingActionKind::Spawn { .. } | PendingActionKind::SpawnBatch { .. } => {
                snap.pending_actions.remove(index);
                let caller = OrchestrationCaller::Agent {
                    node_id: &action.requested_by,
                };
                let plan = self.plan_spawn(&snap, caller, action.proposed_tasks())?;
                let added = self.commit_spawn(
                    emitter,
                    plan,
                    Some((action_id, resolution.unwrap_or("approved"))),
                )?;
                return Ok(ActionOutcome { action, added });
            }
            PendingActionKind::FeedbackIteration {
                reviewer,
                target,
                round,
                tasks,
                held_downstream,
                ..
            } => {
                added = self.commit_feedback_tasks(
                    emitter,
                    &snap,
                    reviewer,
                    target,
                    *round,
                    tasks.clone(),
                    held_downstream.clone(),
                )?;
            }
            PendingActionKind::Failover { .. } => {
                return Err(OrchestrationError::from(
                    "failover actions use the failover approval path".to_string(),
                ));
            }
            PendingActionKind::ReviewEscalation {
                reviewer,
                target,
                round,
                proposed_tasks,
                held_downstream,
                ..
            } => {
                let resolution = resolution.unwrap_or("continue_downstream");
                if resolution == "spawn_extra_round" {
                    if proposed_tasks.is_empty() {
                        return Err(OrchestrationError::from(
                            "this escalation has no proposed extra-round tasks".to_string(),
                        ));
                    }
                    added = self.commit_feedback_tasks(
                        emitter,
                        &snap,
                        reviewer,
                        target,
                        *round,
                        proposed_tasks.clone(),
                        held_downstream.clone(),
                    )?;
                } else if resolution != "continue_downstream" {
                    return Err(OrchestrationError::from(format!(
                        "unknown resolution '{resolution}'"
                    )));
                }
            }
        }
        emitter.mutate_control(|st| {
            if let Some(a) = st.pending_actions.iter_mut().find(|a| a.id == action_id) {
                a.status = PendingActionStatus::Approved;
                a.resolved_at = Some(now_secs());
                a.resolution = Some(resolution.unwrap_or("approved").to_string());
            }
            // Record actually spawned nodes on the stored verdict when an
            // iteration/escalation round was committed.
            if !added.is_empty() {
                if let Some((reviewer, verdict_round)) = match &action.payload {
                    PendingActionKind::FeedbackIteration {
                        reviewer, round, ..
                    }
                    | PendingActionKind::ReviewEscalation {
                        reviewer, round, ..
                    } => Some((reviewer.clone(), *round)),
                    _ => None,
                } {
                    if let Some(n) = st.nodes.get_mut(&reviewer) {
                        if let Some(v) = n
                            .review_verdict
                            .as_mut()
                            .filter(|v| v.round == verdict_round)
                        {
                            v.spawned_nodes = added.clone();
                            v.pending_action_id = None;
                        }
                    }
                }
            }
        });
        Ok(ActionOutcome { action, added })
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_feedback_tasks(
        &self,
        emitter: &Emitter,
        snap: &crate::state::RunState,
        reviewer: &str,
        target: &str,
        round: u32,
        tasks: Vec<Task>,
        mut held: Vec<String>,
    ) -> std::result::Result<Vec<String>, OrchestrationError> {
        if tasks.len() != 2 {
            return Err(OrchestrationError::from(
                "feedback iteration payload must contain exactly two tasks".to_string(),
            ));
        }
        let new_target = tasks[0].id.clone();
        let new_reviewer = tasks[1].id.clone();
        let target_iteration = snap
            .nodes
            .get(target)
            .and_then(|n| n.iteration)
            .unwrap_or(1)
            + 1;
        let reviewer_depth = snap.nodes.get(reviewer).map(|n| n.depth).unwrap_or(0);
        let target_depth = snap.nodes.get(target).map(|n| n.depth).unwrap_or(0);
        let mut runtime_meta = HashMap::new();
        runtime_meta.insert(
            new_target.clone(),
            graph::NodeRuntimeMeta {
                depth: target_depth,
                iteration: Some(target_iteration),
                review_round: 0,
            },
        );
        runtime_meta.insert(
            new_reviewer.clone(),
            graph::NodeRuntimeMeta {
                depth: reviewer_depth,
                iteration: Some(target_iteration),
                review_round: round + 1,
            },
        );
        if snap
            .nodes
            .get(target)
            .is_some_and(|n| n.iteration.is_none())
        {
            runtime_meta.insert(
                target.to_string(),
                graph::NodeRuntimeMeta {
                    depth: target_depth,
                    iteration: Some(1),
                    review_round: snap.nodes.get(target).map(|n| n.review_round).unwrap_or(0),
                },
            );
        }
        if snap
            .nodes
            .get(reviewer)
            .is_some_and(|n| n.iteration.is_none())
        {
            runtime_meta.insert(
                reviewer.to_string(),
                graph::NodeRuntimeMeta {
                    depth: reviewer_depth,
                    iteration: Some(1),
                    review_round: round,
                },
            );
        }
        held.extend(downstream_to_hold(snap, reviewer, Some(target), &[]));
        held.sort();
        held.dedup();
        let old_reviewer = reviewer.to_string();
        let old_target = target.to_string();
        let snap_clone = snap.clone();
        let (ids, _) =
            self.commit_graph_mutation_locked(emitter, tasks, runtime_meta, move |graph| {
                rewire_feedback_downstream(
                    graph,
                    &snap_clone,
                    &held,
                    &old_reviewer,
                    &new_reviewer,
                    &old_target,
                    &new_target,
                );
            })?;
        Ok(ids)
    }

    /// Reject a pending action. Spawn/feedback rejection accepts the current
    /// branch (the downstream hold disappears with the pending action); an
    /// escalation rejection closes the held branch as skipped.
    pub(crate) fn reject_action(
        &self,
        emitter: &Emitter,
        action_id: &str,
        reason: Option<&str>,
    ) -> std::result::Result<ActionOutcome, OrchestrationError> {
        let _admission = self.lock_graph();
        let snap = emitter.persistence_snapshot();
        let action = snap
            .pending_actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
            .ok_or_else(|| format!("no pending action '{action_id}'"))?;
        if !action.is_pending() {
            return Err(OrchestrationError::from(format!(
                "action '{action_id}' is already resolved"
            )));
        }
        if matches!(action.payload, PendingActionKind::Failover { .. }) {
            return Err(OrchestrationError::from(
                "failover actions use the failover rejection path".to_string(),
            ));
        }
        if let PendingActionKind::ReviewEscalation {
            held_downstream, ..
        } = &action.payload
        {
            emitter
                .mutate_nodes_detail_with_state(
                    held_downstream,
                    |_id, node| {
                        if node.status == TaskStatus::Pending {
                            node.status = TaskStatus::Skipped;
                            node.replace_stderr("review gate rejected by operator".to_string());
                        }
                    },
                    |st| {
                        if let Some(a) = st.pending_actions.iter_mut().find(|a| a.id == action_id) {
                            a.status = PendingActionStatus::Rejected;
                            a.resolved_at = Some(now_secs());
                            a.resolution = Some(reason.unwrap_or("rejected").to_string());
                        }
                    },
                )
                .map_err(|e| {
                    OrchestrationError::from(format!(
                        "loading detail journals for rejected escalation: {e}"
                    ))
                })?;
        } else {
            emitter.mutate_control(|st| {
                if let Some(a) = st.pending_actions.iter_mut().find(|a| a.id == action_id) {
                    a.status = PendingActionStatus::Rejected;
                    a.resolved_at = Some(now_secs());
                    a.resolution = Some(reason.unwrap_or("rejected").to_string());
                }
            });
        }
        Ok(ActionOutcome {
            action,
            added: Vec::new(),
        })
    }

    /// Whether a pending node is held back by orchestration even though its
    /// hard DAG dependencies are terminal. Held nodes do not consume a
    /// parallelism slot because they never reach `exec_once` while held.
    pub(crate) fn is_held_by_orchestration(&self, snap: &crate::state::RunState, id: &str) -> bool {
        let upstream = upstream_ids(snap, id);
        for action in snap.pending_actions.iter().filter(|a| a.is_pending()) {
            if action.held_downstream().iter().any(|held| held == id) {
                return true;
            }
            match &action.payload {
                PendingActionKind::Spawn { .. } | PendingActionKind::SpawnBatch { .. } => {
                    if action.proposed_tasks().iter().any(|task| {
                        task.reviews.as_deref().is_some_and(|target| {
                            upstream.contains(target)
                                && id != task.id
                                && snap.nodes.get(id).and_then(|n| n.reviews.as_deref())
                                    != Some(target)
                        })
                    }) {
                        return true;
                    }
                }
                PendingActionKind::FeedbackIteration { reviewer, .. }
                | PendingActionKind::ReviewEscalation { reviewer, .. } => {
                    if upstream.contains(reviewer.as_str()) {
                        return true;
                    }
                }
                PendingActionKind::Failover { .. } => {}
            }
        }
        let Some(node) = snap.nodes.get(id) else {
            return false;
        };
        node.depends_on.iter().any(|dep| {
            snap.nodes.get(dep).is_some_and(|reviewer| {
                reviewer.reviews.is_some()
                    && reviewer.review_verdict.as_ref().is_some_and(|v| {
                        matches!(
                            v.verdict,
                            VerdictKind::ChangesRequested | VerdictKind::Blocked
                        ) && v.spawned_nodes.is_empty()
                            && unresolved_verdict_action(snap, v)
                    })
            })
        })
    }

    /// Reviewer-completion gate: a formal reviewer that finishes without a
    /// structured verdict gets one same-session reminder; after that the
    /// branch is escalated to the operator instead of silently proceeding.
    pub(super) fn review_gate(
        &self,
        emitter: &Emitter,
        task: &Task,
        status: TaskStatus,
        already_nudged: bool,
    ) -> ReviewGate {
        if task.reviews.is_none()
            || status != TaskStatus::Done
            || self.resolved_orchestration().mode == crate::config::OrchestrationMode::Manual
            || self.control.is_none()
        {
            return ReviewGate::None;
        }
        let _admission = self.lock_graph();
        let snap = emitter.persistence_snapshot();
        let Some(node) = snap.nodes.get(&task.id) else {
            return ReviewGate::None;
        };
        if node.review_verdict.is_some() {
            return ReviewGate::None;
        }
        if !already_nudged && resumable(&node.session) {
            let Some(session) = node.session.clone() else {
                return ReviewGate::None;
            };
            let target = task.reviews.as_deref().unwrap_or("its target");
            let text = format!(
                "You are the formal reviewer of `{target}` in a Zori orchestrated run, but you finished without submitting a structured verdict. Inspect the result now and submit exactly one verdict with `zori verdict approve` or `zori verdict request-changes` (or `zori verdict blocked` if the work cannot proceed)."
            );
            emitter.append_turn(
                &task.id,
                Role::System,
                "[zori] reviewer finished without a structured verdict — requesting one in the same session".to_string(),
            );
            return ReviewGate::Nudge(ExecMode::Resume(session, text));
        }

        let exists = snap.pending_actions.iter().any(|a| {
            a.is_pending()
                && matches!(&a.payload,
                    PendingActionKind::ReviewEscalation { reviewer, .. } if reviewer == &task.id)
        });
        if exists {
            return ReviewGate::Escalated;
        }
        let target = task.reviews.clone().unwrap_or_else(|| task.id.clone());
        let held = downstream_to_hold(&snap, &task.id, Some(&target), &[]);
        let action = PendingAction {
            id: next_action_id(&snap.pending_actions),
            status: PendingActionStatus::Pending,
            requested_by: task.id.clone(),
            reason: Some("reviewer finished without submitting a structured verdict".into()),
            created_at: now_secs(),
            resolved_at: None,
            resolution: None,
            payload: PendingActionKind::ReviewEscalation {
                reviewer: task.id.clone(),
                target,
                round: node.review_round.max(1),
                reason: "reviewer finished without submitting a structured verdict".into(),
                verdict: None,
                proposed_tasks: Vec::new(),
                held_downstream: held,
            },
        };
        emitter.mutate_control(|st| st.pending_actions.push(action));
        ReviewGate::Escalated
    }
}
