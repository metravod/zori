use super::run::{NodeClaim, NodeHandoff};
use super::*;
use crate::config::{FailoverMode, FailoverTarget, ResolvedFailover};
use crate::state::{PendingAction, PendingActionKind, PendingActionStatus};

pub(crate) struct FailoverLaunch {
    pub(crate) action: PendingAction,
    pub(crate) claim: NodeClaim,
    pub(crate) prior: NodeHandoff,
}

fn pair_eq(target: &FailoverTarget, harness: &str, model: Option<&str>) -> bool {
    target.harness == harness && target.model.as_deref() == model
}

fn target_pair(target: &FailoverTarget) -> (String, Option<String>) {
    (target.harness.clone(), target.model.clone())
}

fn handoff_count(snap: &crate::state::RunState, node: &str) -> u32 {
    snap.pending_actions
        .iter()
        .filter(|action| action.status == PendingActionStatus::Approved)
        .filter(|action| {
            matches!(
                &action.payload,
                PendingActionKind::Failover { node: id, .. } if id == node
            )
        })
        .filter(|action| action.resolution.as_deref() != Some("retry_same_pair"))
        .count() as u32
}

fn used_pairs(tracked: &TrackedRun, task: &Task) -> Vec<(String, Option<String>)> {
    let mut used = vec![(task.harness.clone(), task.model.clone())];
    let manifest = tracked.art.manifest.snapshot();
    if let Some(entry) = manifest.tasks.get(&task.id) {
        for attempt in entry.attempts.values() {
            if let Some(handoff) = &attempt.details.handoff_from {
                let pair = (handoff.harness.clone(), handoff.model.clone());
                if !used.contains(&pair) {
                    used.push(pair);
                }
            }
        }
    }
    used
}

impl TrackedRun {
    fn valid_failover_target(&self, target: &FailoverTarget) -> bool {
        crate::connectors::resolve(&target.harness, self.flow.harnesses.get(&target.harness))
            .is_ok_and(|conn| conn.is_agent && (target.model.is_none() || conn.supports_model))
    }

    fn failover_candidates(
        &self,
        emitter: &Emitter,
        resolved: &ResolvedFailover,
        task: &Task,
    ) -> Vec<FailoverTarget> {
        self.failover_candidates_from_fleet(
            emitter,
            resolved,
            task,
            crate::fleet::load()
                .into_iter()
                .map(|entry| FailoverTarget::new(entry.harness, Some(entry.model)))
                .collect(),
        )
    }

    pub(crate) fn failover_candidates_from_fleet(
        &self,
        emitter: &Emitter,
        resolved: &ResolvedFailover,
        task: &Task,
        fleet: Vec<FailoverTarget>,
    ) -> Vec<FailoverTarget> {
        let explicit = resolved.to.is_some();
        let configured = resolved.to.clone().unwrap_or_else(|| {
            if resolved.mode == FailoverMode::Auto {
                Vec::new()
            } else {
                fleet
            }
        });
        let used_on_node = used_pairs(self, task);
        let mut out: Vec<FailoverTarget> = Vec::new();
        for target in configured {
            let pair = target_pair(&target);
            if pair_eq(&target, &task.harness, task.model.as_deref())
                || used_on_node.contains(&pair)
                || out.iter().any(|old| target_pair(old) == pair)
                || !self.valid_failover_target(&target)
            {
                continue;
            }
            out.push(target);
        }
        if !explicit {
            let snap = emitter.persistence_snapshot();
            let mut run_pairs: Vec<(String, Option<String>)> = snap
                .nodes
                .values()
                .map(|node| (node.harness.clone(), node.model.clone()))
                .collect();
            let manifest = self.art.manifest.snapshot();
            for entry in manifest.tasks.values() {
                let pair = (entry.harness.clone(), entry.model.clone());
                if !run_pairs.contains(&pair) {
                    run_pairs.push(pair);
                }
            }
            out.sort_by_key(|target| !run_pairs.contains(&target_pair(target)));
        }
        out
    }

    pub(crate) fn failover_policy(
        &self,
        emitter: &Emitter,
        task: &Task,
        failure: &crate::watchdog::FailureInfo,
        unattended: bool,
    ) -> Option<(ResolvedFailover, Vec<FailoverTarget>, u32)> {
        if matches!(
            failure.class,
            crate::watchdog::FailureClass::Config | crate::watchdog::FailureClass::Workspace
        ) {
            return None;
        }
        let resolved = ResolvedFailover::for_task(&self.flow, task);
        if resolved.mode == FailoverMode::Off || !resolved.on.contains(&failure.class) {
            return None;
        }
        if resolved.to.is_none()
            && (resolved.mode == FailoverMode::Auto
                || (unattended && resolved.mode == FailoverMode::Ask))
        {
            return None;
        }
        let snap = emitter.persistence_snapshot();
        let handoffs = handoff_count(&snap, &task.id);
        if handoffs >= resolved.max_handoffs {
            return None;
        }
        let candidates = self.failover_candidates(emitter, &resolved, task);
        let automatic = resolved.mode == FailoverMode::Auto
            || (unattended && resolved.mode == FailoverMode::Ask && resolved.to.is_some());
        let same_pair_retry_useful = failure.class.allows_same_pair_retry()
            || failure.class == crate::watchdog::FailureClass::ProviderQuota;
        if candidates.is_empty() && (automatic || !same_pair_retry_useful) {
            return None;
        }
        Some((resolved, candidates, handoffs))
    }

    pub(crate) fn park_failover(
        &self,
        emitter: &Emitter,
        task: &Task,
        failure: &crate::watchdog::FailureInfo,
        ask_timeout_secs: u64,
        unattended: bool,
    ) -> Result<bool> {
        let Some((resolved, candidates, handoffs)) =
            self.failover_policy(emitter, task, failure, unattended)
        else {
            return Ok(false);
        };
        let _admission = self.admission.lock().expect("admission lock");
        let existing = emitter
            .persistence_snapshot()
            .pending_actions
            .iter()
            .any(|action| {
                action.is_pending()
                    && matches!(
                        &action.payload,
                        PendingActionKind::Failover { node, .. } if node == &task.id
                    )
            });
        if existing {
            return Ok(false);
        }
        let id = emitter.read(|st| super::orchestration::next_action_id(&st.pending_actions));
        let reason = format!(
            "node '{}' failed on {} ({})",
            task.id,
            match &task.model {
                Some(model) => format!("{}/{}", task.harness, model),
                None => task.harness.clone(),
            },
            failure.class.as_str()
        );
        let action = PendingAction {
            id,
            status: PendingActionStatus::Pending,
            requested_by: task.id.clone(),
            reason: Some(reason),
            created_at: now_secs(),
            resolved_at: None,
            resolution: None,
            payload: PendingActionKind::Failover {
                node: task.id.clone(),
                failure: failure.clone(),
                attempts: self
                    .art
                    .manifest
                    .snapshot()
                    .tasks
                    .get(&task.id)
                    .map_or(1, |entry| entry.attempts.len() as u32),
                same_pair_retry: failure.class.allows_same_pair_retry()
                    || failure.class == crate::watchdog::FailureClass::ProviderQuota,
                handoffs,
                max_handoffs: resolved.max_handoffs,
                candidates,
                ask_timeout_secs,
            },
        };
        let note = format!(
            "[zori] failover decision required: {} failed with class `{}`; the node is parked without holding an execution slot",
            match &task.model {
                Some(model) => format!("{}/{}", task.harness, model),
                None => task.harness.clone(),
            },
            failure.class.as_str()
        );
        let action_for_state = action.clone();
        let mutation = emitter.mutate_node_detail_with_state(
            &task.id,
            |n| {
                n.status = TaskStatus::Waiting;
                n.ask = None;
                for q in &mut n.questions {
                    q.closed = true;
                }
                n.push_turn(Role::System, note);
            },
            |st| st.pending_actions.push(action_for_state),
        );
        if let Err(e) = mutation {
            eprintln!(
                "warning: parking failover '{}' without detail mutation: {e}",
                task.id
            );
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(&task.id) {
                    n.status = TaskStatus::Waiting;
                    n.ask = None;
                    for q in &mut n.questions {
                        q.closed = true;
                    }
                }
                st.pending_actions.push(action.clone());
            });
        }
        let automatic = resolved.to.is_some()
            && (resolved.mode == FailoverMode::Auto
                || (unattended && resolved.mode == FailoverMode::Ask));
        if !automatic {
            let stop = self.node_stop_flag(&task.id);
            self.spawn_failover_monitor(emitter, &action, stop);
        }
        Ok(true)
    }

    pub(crate) fn pending_failover_action(&self, emitter: &Emitter, node: &str) -> Option<String> {
        emitter
            .persistence_snapshot()
            .pending_actions
            .iter()
            .find(|action| {
                action.is_pending()
                    && matches!(
                        &action.payload,
                        PendingActionKind::Failover { node: id, .. } if id == node
                    )
            })
            .map(|action| action.id.clone())
    }

    pub(crate) fn failover_auto_enabled(&self, task: &Task) -> bool {
        let resolved = ResolvedFailover::for_task(&self.flow, task);
        resolved.to.is_some()
            && (resolved.mode == FailoverMode::Auto
                || (resolved.mode == FailoverMode::Ask
                    && supervision_settings(&self.flow, task, self.is_unattended()).unattended))
    }

    pub(crate) fn spawn_failover_monitor(
        &self,
        emitter: &Emitter,
        action: &PendingAction,
        stop: StopFlag,
    ) {
        let PendingActionKind::Failover {
            node: _,
            ask_timeout_secs,
            ..
        } = &action.payload
        else {
            return;
        };
        let deadline =
            (*ask_timeout_secs > 0).then(|| action.created_at.saturating_add(*ask_timeout_secs));
        let tracked = self.clone();
        let emitter = emitter.clone();
        let action_id = action.id.clone();
        let mut rx = emitter.subscribe();
        tokio::spawn(async move {
            loop {
                let open = emitter
                    .persistence_snapshot()
                    .pending_actions
                    .iter()
                    .any(|action| {
                        action.id == action_id
                            && action.is_pending()
                            && matches!(action.payload, PendingActionKind::Failover { .. })
                    });
                if !open {
                    return;
                }
                let now = now_secs();
                if deadline.is_some_and(|deadline| now >= deadline) {
                    if let Some((node, detail)) = settle_failover_decision_locked(
                        &tracked,
                        &emitter,
                        &action_id,
                        "failover decision timed out",
                        "failover-timeout",
                        TaskStatus::Failed,
                        PendingActionStatus::Rejected,
                    ) {
                        tracked.disarm(&node);
                        emitter.emit(RunEvent::Finished(&node, TaskStatus::Failed, &detail));
                    }
                    return;
                }
                if stop.is_fired() {
                    let shutdown = tracked.shutdown_in_progress();
                    let resolution = if shutdown {
                        "interrupted by zori shutdown"
                    } else {
                        "stopped by operator"
                    };
                    if let Some((node, detail)) = settle_failover_decision_locked(
                        &tracked,
                        &emitter,
                        &action_id,
                        resolution,
                        "stopped",
                        TaskStatus::Stopped,
                        PendingActionStatus::Cancelled,
                    ) {
                        tracked.disarm(&node);
                        emitter.emit(RunEvent::Finished(&node, TaskStatus::Stopped, &detail));
                    }
                    return;
                }
                let wait = deadline
                    .map(|deadline| deadline.saturating_sub(now).min(1))
                    .unwrap_or(1)
                    .max(1);
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(wait)) => {}
                    _ = stop.fired() => {}
                    msg = rx.recv() => {
                        if matches!(msg, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                            return;
                        }
                    }
                }
            }
        });
    }

    pub(crate) fn spawn_failover_timeouts(&self, emitter: &Emitter) {
        let actions = emitter.persistence_snapshot().pending_actions;
        for action in actions.iter().filter(|action| {
            action.is_pending() && matches!(action.payload, PendingActionKind::Failover { .. })
        }) {
            let PendingActionKind::Failover { node, .. } = &action.payload else {
                continue;
            };
            let stop = self.node_stop_flag(node);
            self.spawn_failover_monitor(emitter, action, stop);
        }
    }

    fn failover_flow_with_task(&self, replacement: &Task) -> Flow {
        let mut flow = self.effective_flow();
        if let Some(slot) = flow.tasks.iter_mut().find(|task| task.id == replacement.id) {
            *slot = replacement.clone();
        }
        flow
    }

    fn persist_flow(&self, flow: &Flow) -> Result<(), OrchestrationError> {
        let yaml = crate::husky::snapshot_yaml(flow)
            .map_err(|e| OrchestrationError::Persistence(format!("serializing run flow: {e}")))?;
        let path = self.out_dir.join("flow.yml");
        artifacts::write_atomic(&path, yaml.as_bytes())
            .map_err(|e| OrchestrationError::Persistence(format!("persisting run flow: {e:#}")))
    }

    fn persist_failover_flow(&self, replacement: &Task) -> Result<(), OrchestrationError> {
        self.persist_flow(&self.failover_flow_with_task(replacement))
    }

    pub(crate) fn approve_failover_action(
        &self,
        emitter: &Emitter,
        action_id: &str,
        resolution: Option<&str>,
        candidate: Option<FailoverTarget>,
    ) -> std::result::Result<FailoverLaunch, OrchestrationError> {
        let _admission = self.lock_graph();
        let snap = emitter.persistence_snapshot();
        let action = snap
            .pending_actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
            .ok_or_else(|| format!("no pending action '{action_id}'"))?;
        if !action.is_pending() {
            return Err(OrchestrationError::conflicting(format!(
                "action '{action_id}' is already resolved"
            )));
        }
        let PendingActionKind::Failover {
            node,
            failure,
            candidates,
            same_pair_retry,
            max_handoffs,
            ..
        } = &action.payload
        else {
            return Err(OrchestrationError::from(format!(
                "action '{action_id}' is not a failover decision"
            )));
        };
        if snap.nodes.get(node).map(|n| n.status) != Some(TaskStatus::Waiting) {
            return Err(OrchestrationError::conflicting(format!(
                "node '{node}' is not parked for failover"
            )));
        }
        if let Some(value) = resolution {
            if value != "retry_same_pair" {
                return Err(OrchestrationError::from(format!(
                    "unknown failover resolution '{value}' (expected retry_same_pair)"
                )));
            }
        }
        let retry_same_pair = resolution == Some("retry_same_pair");
        if retry_same_pair && candidate.is_some() {
            return Err(OrchestrationError::from(
                "retry_same_pair cannot be combined with a failover candidate".to_string(),
            ));
        }
        if retry_same_pair && !same_pair_retry {
            return Err(OrchestrationError::from(
                "same-pair retry is not useful for this failure class".to_string(),
            ));
        }
        let current_handoffs = handoff_count(&snap, node);
        if current_handoffs >= *max_handoffs {
            return Err(OrchestrationError::conflicting(format!(
                "failover handoff budget exhausted for node '{node}' ({current_handoffs}/{max_handoffs})"
            )));
        }
        let target = if retry_same_pair {
            FailoverTarget::new(failure.harness.clone(), failure.model.clone())
        } else {
            let target = candidate
                .or_else(|| candidates.first().cloned())
                .ok_or_else(|| {
                    OrchestrationError::from("no failover candidate is available".to_string())
                })?;
            if pair_eq(&target, &failure.harness, failure.model.as_deref()) {
                return Err(OrchestrationError::from(
                    "failover candidate must differ from the failed harness/model".to_string(),
                ));
            }
            if !self.valid_failover_target(&target) {
                return Err(OrchestrationError::from(format!(
                    "failover candidate '{}' is not a valid agent harness/model",
                    target.label()
                )));
            }
            let listed = candidates
                .iter()
                .any(|candidate| pair_eq(candidate, &target.harness, target.model.as_deref()));
            let in_fleet = crate::fleet::load().iter().any(|entry| {
                entry.harness == target.harness
                    && Some(entry.model.as_str()) == target.model.as_deref()
            });
            if !listed && !in_fleet {
                return Err(OrchestrationError::from(format!(
                    "failover candidate '{}' is neither offered nor in the Fleet",
                    target.label()
                )));
            }
            target
        };

        let prior = NodeHandoff::capture(emitter, node)
            .map_err(|e| OrchestrationError::from(format!("capturing failover handoff: {e:#}")))?
            .ok_or_else(|| OrchestrationError::from(format!("no node '{node}'")))?;
        let mut replacement = self
            .task(node)
            .ok_or_else(|| OrchestrationError::from(format!("no task '{node}'")))?;
        replacement.harness = target.harness.clone();
        replacement.model = target.model.clone();
        let original_task = self
            .task(node)
            .ok_or_else(|| OrchestrationError::from(format!("no task '{node}'")))?;
        self.persist_failover_flow(&replacement)?;
        self.override_task(replacement);

        let claim = match self.claim_manual_locked(emitter, node, NodeAction::Failover) {
            Ok(claim) => claim,
            Err(error) => {
                self.override_task(original_task);
                let rollback_flow = self.effective_flow();
                if let Err(rollback) = self.persist_flow(&rollback_flow) {
                    eprintln!(
                        "warning: rolling back failover flow for '{node}' after a rejected claim: {rollback}"
                    );
                }
                return Err(OrchestrationError::conflicting(error.to_string()));
            }
        };
        let resolution_text = if retry_same_pair {
            "retry_same_pair".to_string()
        } else {
            format!("candidate:{}", target.label())
        };
        emitter.mutate_control(|st| {
            if let Some(n) = st.nodes.get_mut(node) {
                n.harness = target.harness.clone();
                n.model = target.model.clone();
                if !retry_same_pair {
                    let metrics = n.metrics_mut();
                    metrics.handoffs = metrics.handoffs.saturating_add(1);
                }
            }
            if let Some(action) = st.pending_actions.iter_mut().find(|a| a.id == action_id) {
                action.status = PendingActionStatus::Approved;
                action.resolved_at = Some(now_secs());
                action.resolution = Some(resolution_text);
            }
            st.flow_path = self.out_dir.join("flow.yml");
        });
        Ok(FailoverLaunch {
            action,
            claim,
            prior,
        })
    }
    pub(crate) fn reject_failover_action(
        &self,
        emitter: &Emitter,
        action_id: &str,
        reason: Option<&str>,
    ) -> std::result::Result<PendingAction, OrchestrationError> {
        let _admission = self.lock_graph();
        let snap = emitter.persistence_snapshot();
        let action = snap
            .pending_actions
            .iter()
            .find(|a| a.id == action_id)
            .cloned()
            .ok_or_else(|| format!("no pending action '{action_id}'"))?;
        if !action.is_pending() {
            return Err(OrchestrationError::conflicting(format!(
                "action '{action_id}' is already resolved"
            )));
        }
        if !matches!(action.payload, PendingActionKind::Failover { .. }) {
            return Err(OrchestrationError::from(format!(
                "action '{action_id}' is not a failover decision"
            )));
        }
        let resolution = reason.unwrap_or("failover rejected by operator");
        let settled = settle_failover_decision_inner(
            emitter,
            action_id,
            resolution,
            "failover-rejected",
            TaskStatus::Failed,
            PendingActionStatus::Rejected,
        )
        .ok_or_else(|| {
            OrchestrationError::conflicting(format!(
                "failover action '{action_id}' is no longer parked"
            ))
        })?;
        self.disarm(&settled.0);
        emitter.emit(RunEvent::Finished(
            &settled.0,
            TaskStatus::Failed,
            &settled.1,
        ));
        Ok(action)
    }
}

fn settle_failover_decision_inner(
    emitter: &Emitter,
    action_id: &str,
    resolution: &str,
    verdict: &str,
    terminal_status: TaskStatus,
    action_status: PendingActionStatus,
) -> Option<(String, String)> {
    let snap = emitter.persistence_snapshot();
    let action = snap
        .pending_actions
        .iter()
        .find(|a| a.id == action_id)?
        .clone();
    if !action.is_pending() {
        return None;
    }
    let PendingActionKind::Failover { node, .. } = &action.payload else {
        return None;
    };
    if snap.nodes.get(node).map(|n| n.status) != Some(TaskStatus::Waiting) {
        return None;
    }
    let detail = resolution.to_string();
    let node_id = node.clone();
    let node_verdict = verdict.to_string();
    let node_resolution = resolution.to_string();
    let action_resolution = resolution.to_string();
    let mutation = emitter.mutate_node_detail_with_state(
        &node_id,
        |n| {
            n.status = terminal_status;
            n.finished_at = Some(now_secs());
            n.ask = None;
            for q in &mut n.questions {
                q.closed = true;
            }
            n.metrics_mut().verdict = Some(node_verdict);
            n.push_turn(Role::System, format!("[zori] {node_resolution}"));
        },
        |st| {
            if let Some(action) = st.pending_actions.iter_mut().find(|a| a.id == action_id) {
                action.status = action_status;
                action.resolved_at = Some(now_secs());
                action.resolution = Some(action_resolution);
            }
        },
    );
    if let Err(e) = mutation {
        eprintln!("warning: settling failover '{node_id}' without detail mutation: {e}");
        emitter.mutate_control(|st| {
            if let Some(n) = st.nodes.get_mut(&node_id) {
                n.status = terminal_status;
                n.finished_at = Some(now_secs());
                n.ask = None;
                for q in &mut n.questions {
                    q.closed = true;
                }
                n.metrics_mut().verdict = Some(verdict.to_string());
            }
            if let Some(action) = st.pending_actions.iter_mut().find(|a| a.id == action_id) {
                action.status = action_status;
                action.resolved_at = Some(now_secs());
                action.resolution = Some(resolution.to_string());
            }
        });
    }
    Some((node_id, detail))
}

pub(super) fn settle_failover_decision_locked(
    tracked: &TrackedRun,
    emitter: &Emitter,
    action_id: &str,
    resolution: &str,
    verdict: &str,
    terminal_status: TaskStatus,
    action_status: PendingActionStatus,
) -> Option<(String, String)> {
    let _admission = tracked.lock_graph();
    settle_failover_decision_inner(
        emitter,
        action_id,
        resolution,
        verdict,
        terminal_status,
        action_status,
    )
}
