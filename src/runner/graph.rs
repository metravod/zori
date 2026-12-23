//! Live graph edits (D12 as amended 2026-11-26): the operator can add a node
//! to a running run, wire or unwire edges and remove a node that is not
//! working, the way they would open another agent session by hand. The boot
//! spec stays in [`TrackedRun::flow`]; edits live in [`Topology`] plus the
//! per-task overrides, and every reader resolves tasks through
//! [`TrackedRun::task`] / [`TrackedRun::tasks`].

use std::collections::HashSet;

use super::*;
use crate::config::TaskPos;
use crate::state::TaskNode;

/// Tasks added after boot, in insertion order, and boot tasks removed since.
#[derive(Default)]
pub struct Topology {
    pub(super) added: Vec<Task>,
    pub(super) removed: HashSet<String>,
}

/// Runtime orchestration metadata committed together with a graph mutation.
/// Keeping this in the same snapshot mutation as the topology change preserves
/// provenance atomically for canvas subscribers.
#[derive(Debug, Clone, Default)]
pub(super) struct NodeRuntimeMeta {
    pub depth: u32,
    pub iteration: Option<u32>,
    pub review_round: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnblockErrorKind {
    NodeNotFound,
    DependencyNotFound,
    InvalidWithout,
    NotADependency,
    NodeNotRepairable,
    DependencyNotFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnblockError {
    pub(crate) kind: UnblockErrorKind,
    message: String,
}

impl UnblockError {
    fn new(kind: UnblockErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for UnblockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UnblockError {}

/// One atomic edit of a live run's graph. Applied all-or-nothing.
#[derive(Debug, Default, Clone, serde::Deserialize)]
pub struct GraphPatch {
    /// New tasks. Each launches as soon as its inputs settle.
    #[serde(default)]
    pub add: Vec<Task>,
    /// Edges `[from, to]`: `to` starts reading `from`'s result.
    #[serde(default)]
    pub wire: Vec<(String, String)>,
    #[serde(default)]
    pub unwire: Vec<(String, String)>,
    /// Nodes to drop; dependents lose the edge.
    #[serde(default)]
    pub remove: Vec<String>,
    /// Canvas positions (layout only, never affects execution).
    #[serde(default)]
    pub pos: BTreeMap<String, TaskPos>,
}

impl GraphPatch {
    pub fn is_empty(&self) -> bool {
        self.add.is_empty()
            && self.wire.is_empty()
            && self.unwire.is_empty()
            && self.remove.is_empty()
            && self.pos.is_empty()
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Relation invariants for newly introduced tasks. Existing nodes may retain
/// provenance whose referent was later removed; a new mutation, however, must
/// not introduce a dangling review/continuation edge, a self-reference, or a
/// `continues` cycle.
pub(super) fn validate_added_relations(
    graph: &BTreeMap<String, Task>,
    added: &[String],
) -> std::result::Result<(), String> {
    for id in added {
        let task = &graph[id];
        for (field, target) in [
            ("spawned_by", task.spawned_by.as_deref()),
            ("reviews", task.reviews.as_deref()),
            ("continues", task.continues.as_deref()),
        ] {
            if target == Some(task.id.as_str()) {
                return Err(format!("node '{id}': {field} cannot reference itself"));
            }
        }
        for (field, target) in [
            ("reviews", task.reviews.as_deref()),
            ("continues", task.continues.as_deref()),
        ] {
            if let Some(target) = target {
                if !graph.contains_key(target) {
                    return Err(format!(
                        "node '{id}': {field} references unknown node '{target}'"
                    ));
                }
            }
        }
        if let Some(target) = task.reviews.as_deref() {
            if !task.depends_on.iter().any(|d| d == target) {
                return Err(format!(
                    "node '{id}': reviews target '{target}' must also be in depends_on"
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut cur = task.continues.as_deref();
        while let Some(next) = cur {
            if !seen.insert(next) {
                return Err(format!("node '{id}': continues chain contains a cycle"));
            }
            cur = graph.get(next).and_then(|t| t.continues.as_deref());
        }
    }
    Ok(())
}

impl TrackedRun {
    pub(crate) fn lock_graph(&self) -> std::sync::MutexGuard<'_, ()> {
        self.admission.lock().expect("admission lock")
    }

    /// Apply a validated operator edit to a node that has not started yet.
    /// The status check and override share the scheduler's admission lock: if
    /// this update wins, the scheduler necessarily resolves the corrected
    /// task; if the scheduler wins first, the node is no longer `Pending` and
    /// the edit is rejected instead of racing a running process.
    pub fn update_pending_task(
        &self,
        emitter: &Emitter,
        task: Task,
        flow_default_permission: Option<crate::config::PermissionMode>,
    ) -> std::result::Result<(), String> {
        let _admission = self.lock_graph();
        self.update_pending_task_locked(emitter, task, flow_default_permission)
    }

    /// [`update_pending_task`](Self::update_pending_task) with the admission
    /// lock already held, so the control plane can validate and mutate in one
    /// critical section.
    pub(crate) fn update_pending_task_locked(
        &self,
        emitter: &Emitter,
        task: Task,
        flow_default_permission: Option<crate::config::PermissionMode>,
    ) -> std::result::Result<(), String> {
        let snap = emitter.persistence_snapshot();
        let Some(node) = snap.nodes.get(&task.id) else {
            return Err(format!("no node '{}'", task.id));
        };
        let is_crew = snap.kind == crate::state::RunKind::Crew;
        if is_crew {
            if node.status.is_active() {
                return Err(format!(
                    "member '{}' is {} — wait for it or stop it before editing",
                    task.id,
                    node.status.label()
                ));
            }
        } else if node.status != TaskStatus::Pending && node.status != TaskStatus::Skipped {
            return Err(format!(
                "node '{}' is {}, not pending/skipped — only nodes that never started can be edited in place",
                task.id,
                node.status.label()
            ));
        }
        let skipped_repair = !is_crew && node.status == TaskStatus::Skipped;
        let resumable_flag = is_crew.then(|| {
            connectors::resolve(&task.harness, self.flow.harnesses.get(&task.harness))
                .map(|c| crate::crew::context::is_connector_resumable(&c))
                .unwrap_or(true)
        });
        self.override_task(task.clone());
        emitter.mutate_control(|st| {
            if let Some(node) = st.nodes.get_mut(&task.id) {
                let model_or_harness_changed =
                    node.harness != task.harness || node.model != task.model;
                node.harness = task.harness.clone();
                node.model = task.model.clone();
                node.optional = task.optional;
                node.permission_mode = task.permission_mode.or(flow_default_permission);
                if skipped_repair {
                    // A skipped node never executed, so narrowing its edges is
                    // a graph repair rather than a rewrite of history. Moving it
                    // back to Pending makes the ordinary admission path apply
                    // the corrected brief atomically with the corrected edges.
                    node.depends_on = task.depends_on.clone();
                    node.status = TaskStatus::Pending;
                    st.status = crate::state::RunStatus::Running;
                }
                if is_crew {
                    node.role = task.role.clone();
                    node.resumable = resumable_flag;
                    if model_or_harness_changed {
                        node.session = None;
                    }
                }
            }
            if is_crew {
                if let Some(crew) = st.crew.as_mut() {
                    crew.bump_version();
                }
            }
        });
        Ok(())
    }

    /// Mark terminal non-`Done` dependencies as explicitly missing for a
    /// skipped/pending consumer and return the consumer to ordinary admission.
    /// The edge remains in `depends_on` for provenance; execution resolves its
    /// output to the standard placeholder and omits its patch. Caller holds the
    /// admission lock, making validation, the task override and the status
    /// transition one atomic control-plane operation.
    pub(crate) fn validated_unblock_task_locked(
        &self,
        emitter: &Emitter,
        id: &str,
        without: &[String],
    ) -> std::result::Result<Task, UnblockError> {
        if without.is_empty() {
            return Err(UnblockError::new(
                UnblockErrorKind::InvalidWithout,
                "invalid_without: at least one dependency is required",
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for dep in without {
            if !seen.insert(dep) {
                return Err(UnblockError::new(
                    UnblockErrorKind::InvalidWithout,
                    format!("invalid_without: duplicate dependency '{dep}'"),
                ));
            }
        }
        let mut task = self.task(id).ok_or_else(|| {
            UnblockError::new(
                UnblockErrorKind::NodeNotFound,
                format!("node_not_found: no node '{id}'"),
            )
        })?;
        let snap = emitter.persistence_snapshot();
        let node = snap.nodes.get(id).ok_or_else(|| {
            UnblockError::new(
                UnblockErrorKind::NodeNotFound,
                format!("node_not_found: no node '{id}'"),
            )
        })?;
        if !matches!(node.status, TaskStatus::Pending | TaskStatus::Skipped) {
            return Err(UnblockError::new(
                UnblockErrorKind::NodeNotRepairable,
                format!(
                    "node_not_repairable: node '{id}' is {}, not pending/skipped",
                    node.status.label()
                ),
            ));
        }
        for dep in without {
            if !task.depends_on.iter().any(|d| d == dep) {
                return Err(UnblockError::new(
                    UnblockErrorKind::NotADependency,
                    format!("not_a_dependency: node '{id}' does not depend on '{dep}'"),
                ));
            }
            let Some(parent) = snap.nodes.get(dep) else {
                return Err(UnblockError::new(
                    UnblockErrorKind::DependencyNotFound,
                    format!("dependency_not_found: no node '{dep}'"),
                ));
            };
            if !parent.status.is_terminal() || parent.status == TaskStatus::Done {
                return Err(UnblockError::new(
                    UnblockErrorKind::DependencyNotFailed,
                    format!(
                        "dependency_not_failed: dependency '{dep}' is {}; unblock requires a terminal non-done dependency",
                        parent.status.label()
                    ),
                ));
            }
        }
        for dep in without {
            if !task.allow_missing.iter().any(|missing| missing == dep) {
                task.allow_missing.push(dep.clone());
            }
        }
        Ok(task)
    }

    pub(crate) fn apply_unblock_task_locked(&self, emitter: &Emitter, task: Task) {
        let id = task.id.clone();
        self.override_task(task);
        emitter.mutate_control(|st| {
            if let Some(node) = st.nodes.get_mut(&id) {
                if node.status == TaskStatus::Skipped {
                    node.status = TaskStatus::Pending;
                }
                // `Pending` alone leaves a completed run status unchanged in
                // `recompute_status`; this control action is explicit work
                // resumption just like a manual rerun.
                st.status = crate::state::RunStatus::Running;
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn unblock_task_locked(
        &self,
        emitter: &Emitter,
        id: &str,
        without: &[String],
    ) -> std::result::Result<(), UnblockError> {
        let task = self.validated_unblock_task_locked(emitter, id, without)?;
        self.apply_unblock_task_locked(emitter, task);
        Ok(())
    }

    /// Every live task, boot tasks first, then added ones, edits applied.
    pub fn tasks(&self) -> Vec<Task> {
        let topo = self.topology.read().expect("topology lock");
        let overrides = self.overrides.read().expect("overrides lock");
        // A removed boot id may have been reintroduced with a different spec.
        let added: HashMap<_, _> = topo.added.iter().map(|t| (&t.id, t)).collect();
        let mut seen = HashSet::new();
        self.flow
            .tasks
            .iter()
            .chain(&topo.added)
            .filter(|t| !topo.removed.contains(&t.id) && seen.insert(&t.id))
            .map(|t| {
                overrides
                    .get(&t.id)
                    .or_else(|| added.get(&t.id).copied())
                    .unwrap_or(t)
                    .clone()
            })
            .collect()
    }

    /// Level plan of the live graph (boot plan plus edits).
    pub fn live_levels(&self) -> Vec<Vec<String>> {
        let pairs: Vec<(String, Vec<String>)> = self
            .tasks()
            .into_iter()
            .map(|t| (t.id, t.depends_on))
            .collect();
        build_plan(&pairs)
            .map(|p| p.levels)
            .unwrap_or_else(|_| self.plan.levels.clone())
    }

    pub(super) fn is_removed(&self, id: &str) -> bool {
        self.topology
            .read()
            .expect("topology lock")
            .removed
            .contains(id)
    }

    /// Validate and apply `patch` to the live graph and the snapshot. Returns
    /// the ids of the added nodes, for the caller to [`launch`](Self::launch).
    pub fn apply_patch(
        &self,
        emitter: &Emitter,
        patch: &GraphPatch,
    ) -> std::result::Result<Vec<String>, String> {
        let _admission = self.lock_graph();
        let snap = emitter.persistence_snapshot();
        let is_crew = snap.kind == crate::state::RunKind::Crew;
        if is_crew && (!patch.wire.is_empty() || !patch.unwire.is_empty()) {
            return Err("crew mode has no DAG edges".to_string());
        }
        let status = |id: &str| snap.nodes.get(id).map(|n| n.status);
        let mut graph: BTreeMap<String, Task> = self
            .tasks()
            .into_iter()
            .map(|t| (t.id.clone(), t))
            .collect();
        let before = graph.clone();

        for id in &patch.remove {
            if graph.remove(id).is_none() {
                return Err(format!("no node '{id}'"));
            }
            if status(id).is_some_and(|status| status.is_active()) {
                return Err(format!(
                    "node '{id}' is working — wait for it or stop it first"
                ));
            }
            for t in graph.values_mut() {
                t.depends_on.retain(|d| d != id);
                t.allow_missing.retain(|d| d != id);
            }
        }
        for t in &patch.add {
            let id = t.id.trim();
            if is_crew {
                let mut trimmed = t.clone();
                trimmed.id = id.to_string();
                let errs = crate::config::validate_crew_task(&trimmed);
                if !errs.is_empty() {
                    return Err(errs.join("; "));
                }
            } else if !valid_id(id) {
                return Err(format!(
                    "node id '{}' must be letters, digits, '-', '_' or '.'",
                    t.id
                ));
            }
            if snap
                .pending_actions
                .iter()
                .filter(|a| a.is_pending())
                .flat_map(crate::state::PendingAction::proposed_tasks)
                .any(|task| task.id == id)
            {
                return Err(format!("a node named '{id}' is pending approval"));
            }
            if graph.contains_key(id)
                || snap.nodes.contains_key(id) && !patch.remove.iter().any(|r| r == id)
            {
                return Err(format!("a node named '{id}' already exists"));
            }
            let conn = connectors::resolve(&t.harness, self.flow.harnesses.get(&t.harness))
                .map_err(|e| format!("node '{id}': {e:#}"))?;
            if t.model.is_some() && !conn.supports_model {
                return Err(format!(
                    "node '{id}': harness '{}' cannot set a model per run",
                    t.harness
                ));
            }
            let mut t = t.clone();
            t.id = id.to_string();
            graph.insert(t.id.clone(), t);
        }
        for (from, to) in &patch.wire {
            if !graph.contains_key(from) {
                return Err(format!("no node '{from}'"));
            }
            let t = graph.get_mut(to).ok_or_else(|| format!("no node '{to}'"))?;
            if !t.depends_on.contains(from) {
                t.depends_on.push(from.clone());
            }
        }
        for (from, to) in &patch.unwire {
            let t = graph.get_mut(to).ok_or_else(|| format!("no node '{to}'"))?;
            if t.in_field.contains(&format!("${{steps.{from}.")) {
                return Err(format!("'{to}' quotes ${{steps.{from}…}} in its brief — edit the brief before unwiring"));
            }
            t.depends_on.retain(|d| d != from);
            t.allow_missing.retain(|d| d != from);
        }
        let added_ids: Vec<String> = patch.add.iter().map(|t| t.id.trim().to_string()).collect();
        validate_added_relations(&graph, &added_ids)?;
        for (id, t) in &graph {
            if t.depends_on.iter().any(|d| !graph.contains_key(d)) {
                return Err(format!("node '{id}' depends on a node that does not exist"));
            }
            if t.allow_missing.iter().any(|d| !t.depends_on.contains(d)) {
                return Err(format!(
                    "node '{id}' has allow_missing entries outside depends_on"
                ));
            }
            let rewired = before.get(id).is_some_and(|b| b.depends_on != t.depends_on);
            if rewired && status(id).is_some_and(|status| status.is_active()) {
                return Err(format!(
                    "node '{id}' is working — rewire it when it settles"
                ));
            }
        }
        let levels = if is_crew {
            let ids: Vec<String> = graph.keys().cloned().collect();
            if ids.is_empty() {
                Vec::new()
            } else {
                vec![ids]
            }
        } else {
            let pairs: Vec<(String, Vec<String>)> = graph
                .values()
                .map(|t| (t.id.clone(), t.depends_on.clone()))
                .collect();
            build_plan(&pairs).map_err(|e| format!("{e}"))?.levels
        };
        for (id, p) in &patch.pos {
            if let Some(t) = graph.get_mut(id) {
                t.pos = Some(*p);
            }
        }

        if before == graph && patch.add.is_empty() && patch.remove.is_empty() {
            return Ok(Vec::new());
        }
        let added = added_ids;
        let removed_for_crew = patch.remove.clone();
        let rewired = self.commit_graph_changes(
            emitter,
            &before,
            &graph,
            &added,
            &patch.remove,
            levels,
            &HashMap::new(),
            |st| {
                if is_crew {
                    for id in &added {
                        if let (Some(t), Some(n)) = (graph.get(id), st.nodes.get_mut(id)) {
                            n.role = t.role.clone();
                            n.resumable = Some(
                                connectors::resolve(
                                    &t.harness,
                                    self.flow.harnesses.get(&t.harness),
                                )
                                .map(|c| crate::crew::context::is_connector_resumable(&c))
                                .unwrap_or(true),
                            );
                        }
                    }
                    if !removed_for_crew.is_empty() {
                        crate::crew::scheduler::handle_members_removed(self, st, &removed_for_crew);
                    }
                    if let Some(crew) = st.crew.as_mut() {
                        crew.bump_version();
                    }
                }
            },
        );
        for id in &rewired {
            self.mark_downstream_stale(emitter, id);
        }
        Ok(added)
    }

    /// Commit an already validated graph transformation to topology, overrides,
    /// and the observable snapshot in one admission-critical section. Returns
    /// the existing nodes whose dependency wiring changed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_graph_changes(
        &self,
        emitter: &Emitter,
        before: &BTreeMap<String, Task>,
        graph: &BTreeMap<String, Task>,
        added: &[String],
        removed: &[String],
        levels: Vec<Vec<String>>,
        runtime_meta: &HashMap<String, NodeRuntimeMeta>,
        finish: impl FnOnce(&mut crate::state::RunState),
    ) -> Vec<String> {
        let mut rewired: Vec<String> = Vec::new();
        {
            let mut topo = self.topology.write().expect("topology lock");
            let mut ov = self.overrides.write().expect("overrides lock");
            for id in removed {
                topo.added.retain(|t| &t.id != id);
                topo.removed.insert(id.clone());
            }
            for id in added {
                topo.removed.remove(id);
                topo.added.push(graph[id].clone());
                ov.remove(id);
            }
            for (id, t) in graph {
                if added.contains(id) {
                    continue;
                }
                if before.get(id).is_some_and(|b| b.depends_on != t.depends_on) {
                    rewired.push(id.clone());
                }
                if before
                    .get(id)
                    .is_some_and(|b| b.depends_on != t.depends_on || b.pos != t.pos)
                {
                    ov.insert(id.clone(), t.clone());
                }
            }
        }
        emitter.mutate_control(|st| {
            for id in removed {
                st.nodes.remove(id);
            }
            for id in added {
                let t = &graph[id];
                let mut node = TaskNode::new(
                    id,
                    &t.harness,
                    t.model.clone(),
                    t.optional,
                    t.depends_on.clone(),
                );
                node.permission_mode = t.permission_mode.or(self.flow.permission_mode);
                node.apply_task_relations(t);
                if let Some(meta) = runtime_meta.get(id) {
                    node.depth = meta.depth;
                    node.iteration = meta.iteration;
                    node.review_round = meta.review_round;
                }
                st.nodes.insert(id.clone(), node);
            }
            for id in &rewired {
                if let Some(n) = st.nodes.get_mut(id) {
                    n.depends_on = graph[id].depends_on.clone();
                    if n.status == TaskStatus::Done {
                        n.status = TaskStatus::Stale;
                    }
                }
            }
            for (id, meta) in runtime_meta {
                if added.iter().any(|a| a == id) {
                    continue;
                }
                if let Some(n) = st.nodes.get_mut(id) {
                    n.depth = meta.depth;
                    n.iteration = meta.iteration;
                    n.review_round = meta.review_round;
                }
            }
            st.levels = levels;
            finish(st);
        });
        rewired
    }
}
