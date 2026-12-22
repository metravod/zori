//! Crew scheduler (`CrewCoordinator`): FIFO per-member queues, bounded
//! `max_parallel` concurrency, per-`cwd` `RwLock` with `read_only`, structured
//! `ask`/`handoff`/`reply` routing, fan-out barriers with reserved hop budget,
//! cycle detection, pause/resume, stop invocation/chain, and restart recovery.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use futures_util::FutureExt;

use crate::config::{ResolvedCrewConfig, Workspace};
use crate::control::{AgentClaims, AgentScope};
use crate::crew::context::{
    build_artifact_record, is_connector_resumable, is_member_read_only, render_fresh_prompt,
    render_resume_prompt, truncate_chat_summary, CHAT_SUMMARY_MAX_CHARS,
};
use crate::crew::model::{
    AskWait, AskWaitStatus, ChainStatus, CrewArtifact, CrewChain, CrewInvocation, CrewMessage,
    CrewMessageKind, CrewMessageMetrics, CrewState, InvocationStatus, InvocationTrigger,
};
use crate::runner::core::{ResetPolicy, TokenGrant, TurnInput, TurnRequest, WorkspaceStrategy};
use crate::runner::TrackedRun;
use crate::state::{Emitter, Role, RunState, SessionRef, TaskStatus};
use crate::watchdog::Verdict;

pub const MAX_CREW_MESSAGE_BYTES: usize = 16_384;
pub const MAX_CREW_ARTIFACT_BYTES: usize = 10 * 1024 * 1024;

/// Structured domain errors returned by [`CrewCoordinator`] and mapped to HTTP
/// status codes + `{ "error", "code" }` payloads in `src/ui/crew.rs`.
#[derive(Debug, Clone)]
pub enum CrewError {
    BadRequest { code: &'static str, message: String },
    Forbidden { code: &'static str, message: String },
    NotFound { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    PayloadTooLarge { code: &'static str, message: String },
    Internal(String),
}

impl CrewError {
    pub fn bad(code: &'static str, msg: impl Into<String>) -> Self {
        Self::BadRequest {
            code,
            message: msg.into(),
        }
    }
    pub fn forbidden(code: &'static str, msg: impl Into<String>) -> Self {
        Self::Forbidden {
            code,
            message: msg.into(),
        }
    }
    pub fn not_found(code: &'static str, msg: impl Into<String>) -> Self {
        Self::NotFound {
            code,
            message: msg.into(),
        }
    }
    pub fn conflict(code: &'static str, msg: impl Into<String>) -> Self {
        Self::Conflict {
            code,
            message: msg.into(),
        }
    }
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest { code, .. }
            | Self::Forbidden { code, .. }
            | Self::NotFound { code, .. }
            | Self::Conflict { code, .. }
            | Self::PayloadTooLarge { code, .. } => code,
            Self::Internal(_) => "internal_error",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest { message, .. }
            | Self::Forbidden { message, .. }
            | Self::NotFound { message, .. }
            | Self::Conflict { message, .. }
            | Self::PayloadTooLarge { message, .. }
            | Self::Internal(message) => message,
        }
    }
}

/// Result returned by [`CrewCoordinator::agent_say`].
#[derive(Debug, Clone)]
pub struct AgentSayResult {
    pub message: CrewMessage,
    pub invocations: Vec<CrewInvocation>,
    pub ask_waits: Vec<AskWait>,
    pub paused: bool,
    pub chain_hops_used: u32,
    pub chain_hops_limit: u32,
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn dedup_preserve(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim().to_string();
        if !trimmed.is_empty() && seen.insert(trimmed.clone()) {
            out.push(trimmed);
        }
    }
    out
}

/// Coordinates queued invocations, per-cwd locks, and inter-agent routing for
/// one live `RunKind::Crew` run.
pub struct CrewCoordinator {
    emitter: Emitter,
    tracked: TrackedRun,
    cwd_locks: Arc<StdMutex<HashMap<PathBuf, Arc<tokio::sync::RwLock<()>>>>>,
    wakeup: Arc<tokio::sync::Notify>,
    in_flight_members: Arc<StdMutex<HashSet<String>>>,
    parent_done: Arc<tokio::sync::Notify>,
}

/// Owns one member's slot in `in_flight_members` for the lifetime of a
/// worker: a panic unwinding through `execute_invocation` still releases it.
struct MemberGuard {
    coord: Arc<CrewCoordinator>,
    member: String,
    armed: bool,
}

impl MemberGuard {
    fn release(&mut self) {
        if std::mem::take(&mut self.armed) {
            self.coord.release_member(&self.member);
        }
    }
}

impl Drop for MemberGuard {
    fn drop(&mut self) {
        self.release();
    }
}

impl CrewCoordinator {
    pub fn new(emitter: Emitter, tracked: TrackedRun) -> Arc<Self> {
        Arc::new(Self {
            emitter,
            tracked,
            cwd_locks: Arc::new(StdMutex::new(HashMap::new())),
            wakeup: Arc::new(tokio::sync::Notify::new()),
            in_flight_members: Arc::new(StdMutex::new(HashSet::new())),
            parent_done: Arc::new(tokio::sync::Notify::new()),
        })
    }

    pub fn wake(&self) {
        self.wakeup.notify_one();
    }

    fn cwd_lock_for(&self, cwd: &PathBuf) -> Arc<tokio::sync::RwLock<()>> {
        let canonical = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.clone());
        let mut map = self.cwd_locks.lock().unwrap_or_else(|p| p.into_inner());
        map.entry(canonical)
            .or_insert_with(|| Arc::new(tokio::sync::RwLock::new(())))
            .clone()
    }

    /// Background dispatcher loop. Runs until the console shutdown flag fires,
    /// spawning at most one worker per member while respecting `auto_paused`
    /// and `WaitingReply` priority.
    pub async fn run_loop(self: Arc<Self>) {
        let shutdown = self.tracked.shutdown_flag();
        loop {
            if shutdown.is_fired() {
                break;
            }
            let to_spawn = self.claim_ready_invocations();
            for (member, inv_id) in to_spawn {
                let coord = self.clone();
                let worker_member = member.clone();
                let worker_inv = inv_id.clone();
                tokio::spawn(async move {
                    let run = coord.execute_invocation(&worker_member, &worker_inv);
                    if let Err(panic) = std::panic::AssertUnwindSafe(run).catch_unwind().await {
                        let reason = panic
                            .downcast_ref::<&str>()
                            .map(|s| (*s).to_string())
                            .or_else(|| panic.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "unknown panic".to_string());
                        coord.settle_invocation_failure(
                            &worker_member,
                            &worker_inv,
                            TaskStatus::Failed,
                            InvocationStatus::Failed,
                            format!("crew worker panicked: {reason}"),
                        );
                    }
                });
            }
            let notified = self.wakeup.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if shutdown.is_fired() {
                break;
            }
            // Re-check once after enabling notification to avoid lost wakeups.
            if self.has_dispatchable_work() {
                continue;
            }
            tokio::select! {
                biased;
                _ = shutdown.fired() => break,
                _ = notified => {}
            }
        }
    }

    fn has_dispatchable_work(&self) -> bool {
        let in_flight = self
            .in_flight_members
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        self.emitter.read(|st| {
            let Some(crew) = &st.crew else {
                return false;
            };
            for (member, queue) in &crew.queues {
                let Some(head_id) = queue.first() else {
                    continue;
                };
                if in_flight.contains(member) {
                    continue;
                }
                let Some(node) = st.nodes.get(member) else {
                    continue;
                };
                if node.status.is_active() {
                    continue;
                }
                let Some(inv) = crew.invocation(head_id) else {
                    continue;
                };
                if inv.status != InvocationStatus::Queued {
                    continue;
                }
                if crew.has_waiting_reply(member) && inv.trigger != InvocationTrigger::AskResume {
                    continue;
                }
                if crew.auto_paused && inv.trigger != InvocationTrigger::User {
                    continue;
                }
                return true;
            }
            false
        })
    }

    fn claim_ready_invocations(&self) -> Vec<(String, String)> {
        let mut claimed = Vec::new();
        let mut in_flight = self
            .in_flight_members
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let now = now_secs();
        self.emitter.mutate_control_if_changed(|st| {
            let roster = crate::crew::context::roster_of(st);
            let Some(crew) = st.crew.as_mut() else {
                return false;
            };
            let members: Vec<String> = crew.queues.keys().cloned().collect();
            let mut mutated = false;
            for member in members {
                if in_flight.contains(&member) {
                    continue;
                }
                let Some(node_active) = st.nodes.get(&member).map(|n| n.status.is_active()) else {
                    continue;
                };
                if node_active {
                    continue;
                }
                // Drop any stale non-Queued ids from the front of the queue.
                while let Some(front_id) = crew.queues.get(&member).and_then(|q| q.first()).cloned()
                {
                    let is_queued = crew
                        .invocation(&front_id)
                        .is_some_and(|i| i.status == InvocationStatus::Queued);
                    if !is_queued {
                        if let Some(q) = crew.queues.get_mut(&member) {
                            q.remove(0);
                        }
                        mutated = true;
                    } else {
                        break;
                    }
                }
                let Some(head_id) = crew.queues.get(&member).and_then(|q| q.first()).cloned()
                else {
                    continue;
                };
                let waiting_reply = crew.has_waiting_reply(&member);
                let Some((trigger, was_paused_by_gate)) = crew
                    .invocation(&head_id)
                    .map(|i| (i.trigger, i.paused_by_gate))
                else {
                    continue;
                };
                // Decision #2: while member is in WaitingReply, only its own
                // AskResume may run; other queued messages wait behind it.
                if waiting_reply && trigger != InvocationTrigger::AskResume {
                    continue;
                }
                // Pause gate blocks autonomous invocations (`Ask`/`Handoff`/`AskResume`).
                if crew.auto_paused && trigger != InvocationTrigger::User {
                    if !was_paused_by_gate {
                        if let Some(inv) = crew.invocation_mut(&head_id) {
                            inv.paused_by_gate = true;
                            mutated = true;
                        }
                    }
                    continue;
                }
                if let Some(q) = crew.queues.get_mut(&member) {
                    q.remove(0);
                }
                // ADR §4.5(B): the next resume prompt carries the roster
                // delta against what this member saw on its previous turn.
                let team_updates = crew
                    .roster_seen
                    .get(&member)
                    .and_then(|seen| crate::crew::context::roster_delta(seen, &roster, &member));
                if let Some(inv) = crew.invocation_mut(&head_id) {
                    inv.status = InvocationStatus::Running;
                    inv.paused_by_gate = false;
                    inv.started_at = Some(now);
                    inv.team_updates = team_updates;
                }
                crew.roster_seen.insert(member.clone(), roster.clone());
                if let Some(node) = st.nodes.get_mut(&member) {
                    node.status = TaskStatus::Queued;
                    node.queued_at = Some(now);
                }
                in_flight.insert(member.clone());
                claimed.push((member, head_id));
                mutated = true;
            }
            if mutated {
                crew.bump_version();
            }
            mutated
        });
        claimed
    }

    /// Operator sends a Team Chat message to 1..N members (§4.2.3).
    pub fn send_user_message(
        &self,
        to: Vec<String>,
        body: String,
        reply_to: Option<String>,
        new_session: bool,
    ) -> Result<(CrewMessage, CrewChain, Vec<CrewInvocation>), CrewError> {
        if body.trim().is_empty() {
            return Err(CrewError::bad("empty_body", "message body cannot be empty"));
        }
        if body.len() > MAX_CREW_MESSAGE_BYTES {
            return Err(CrewError::bad(
                "body_too_large",
                format!("message body exceeds {MAX_CREW_MESSAGE_BYTES} bytes"),
            ));
        }
        let targets = dedup_preserve(to);
        if targets.is_empty() {
            return Err(CrewError::bad(
                "empty_target",
                "at least one target member is required in 'to'",
            ));
        }

        let now = now_secs();
        let mut outcome: Result<(CrewMessage, CrewChain, Vec<CrewInvocation>), CrewError> =
            Err(CrewError::Internal("uninitialized".into()));

        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                outcome = Err(CrewError::bad("not_crew", "run is not a Crew"));
                return false;
            };
            for m in &targets {
                if !st.nodes.contains_key(m) {
                    outcome = Err(CrewError::bad(
                        "unknown_member",
                        format!("unknown crew member '{m}'"),
                    ));
                    return false;
                }
                let qlen = crew.queues.get(m).map_or(0, Vec::len);
                if qlen >= crew.config.max_queue_per_member {
                    outcome = Err(CrewError::conflict(
                        "queue_full",
                        format!(
                            "member '@{m}' queue is full ({}/{})",
                            qlen, crew.config.max_queue_per_member
                        ),
                    ));
                    return false;
                }
            }
            if let Some(ref reply_id) = reply_to {
                if crew.message(reply_id).is_none() {
                    outcome = Err(CrewError::bad(
                        "unknown_reply_to",
                        format!("unknown reply_to message '{reply_id}'"),
                    ));
                    return false;
                }
            }

            let chain_seq = crew.alloc_seq();
            let chain_id = format!("chain-{chain_seq}");
            let msg_seq = crew.alloc_seq();
            let msg_id = format!("msg-{msg_seq}");

            let chain = CrewChain {
                id: chain_id.clone(),
                root_message: msg_id.clone(),
                autonomous_hops_used: 0,
                reserved_ask_resumes: 0,
                autonomous_hops_limit: crew.config.max_autonomous_hops,
                status: ChainStatus::Active,
                created_at: now,
                updated_at: Some(now),
            };
            let msg = CrewMessage {
                id: msg_id.clone(),
                seq: msg_seq,
                author: "user".to_string(),
                to: targets.clone(),
                reply_to: reply_to.clone(),
                kind: CrewMessageKind::User,
                body: body.clone(),
                artifacts: Vec::new(),
                invocation: None,
                chain_id: chain_id.clone(),
                created_at: now,
                metrics: None,
            };

            let mut invs = Vec::with_capacity(targets.len());
            for m in &targets {
                let node = st.nodes.get_mut(m).expect("checked");
                if new_session && !node.status.is_active() {
                    node.session = None;
                }
                let inv_seq = crew.alloc_seq();
                let inv = CrewInvocation {
                    id: format!("inv-{inv_seq}"),
                    seq: inv_seq,
                    member: m.clone(),
                    attempt_nonce: None,
                    trigger: InvocationTrigger::User,
                    trigger_message: msg_id.clone(),
                    initiated_by: "user".to_string(),
                    parent_invocation: None,
                    fulfills_ask_id: None,
                    chain_id: chain_id.clone(),
                    hop_index: 0,
                    ask_depth: 0,
                    fresh_session: new_session,
                    paused_by_gate: false,
                    status: InvocationStatus::Queued,
                    harness: node.harness.clone(),
                    model: node.model.clone(),
                    input_artifacts: Vec::new(),
                    artifacts: Vec::new(),
                    result_message: None,
                    error: None,
                    queued_at: now,
                    started_at: None,
                    ended_at: None,
                    tokens: None,
                    cost_usd: None,
                    wait_for_parent_finish: false,
                    explicit_reply_message: None,
                    ask_resume_waits: Vec::new(),
                    reserved_ask_resume: false,
                    team_updates: None,
                };
                crew.queues
                    .entry(m.clone())
                    .or_default()
                    .push(inv.id.clone());
                crew.invocations.push(inv.clone());
                invs.push(inv);
            }

            crew.chains.insert(chain_id, chain.clone());
            crew.messages.push(msg.clone());
            crew.bump_version();
            outcome = Ok((msg, chain, invs));
            true
        });

        if outcome.is_ok() {
            self.wake();
        }
        outcome
    }

    /// Scoped agent calls `/crew/say` (`ask`, `handoff`, `reply`, `result`).
    /// Author and invocation identity come STRICTLY from `claims` (anti-spoofing).
    pub fn agent_say(
        &self,
        claims: &AgentClaims,
        to: Vec<String>,
        kind: CrewMessageKind,
        body: String,
        artifacts: Vec<String>,
    ) -> Result<AgentSayResult, CrewError> {
        let Some(inv_id) = claims.invocation_id.as_deref() else {
            return Err(CrewError::forbidden(
                "missing_invocation_claim",
                "agent token is not bound to a Crew invocation",
            ));
        };
        if !matches!(
            kind,
            CrewMessageKind::Ask
                | CrewMessageKind::Handoff
                | CrewMessageKind::Reply
                | CrewMessageKind::Result
        ) {
            return Err(CrewError::bad(
                "invalid_kind",
                "kind must be one of: ask, handoff, reply, result",
            ));
        }
        if body.trim().is_empty() {
            return Err(CrewError::bad("empty_body", "message body cannot be empty"));
        }
        if body.len() > MAX_CREW_MESSAGE_BYTES {
            return Err(CrewError::bad(
                "body_too_large",
                format!("message body exceeds {MAX_CREW_MESSAGE_BYTES} bytes"),
            ));
        }

        let author = claims.node_id.clone();
        let targets = dedup_preserve(to);
        let explicit_artifacts = dedup_preserve(artifacts);
        let now = now_secs();
        let mut outcome: Result<AgentSayResult, CrewError> =
            Err(CrewError::Internal("uninitialized".into()));

        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                outcome = Err(CrewError::bad("not_crew", "run is not a Crew"));
                return false;
            };
            let Some(sender_inv) = crew.invocation(inv_id).cloned() else {
                outcome = Err(CrewError::forbidden(
                    "unknown_invocation",
                    format!("invocation '{inv_id}' not found"),
                ));
                return false;
            };
            if sender_inv.member != author || !sender_inv.status.is_running() {
                outcome = Err(CrewError::forbidden(
                    "inactive_invocation",
                    format!("invocation '{inv_id}' is not actively running for '@{author}'"),
                ));
                return false;
            }
            let Some(chain_snapshot) = crew.chains.get(&sender_inv.chain_id).cloned() else {
                outcome = Err(CrewError::conflict(
                    "unknown_chain",
                    format!("chain '{}' not found", sender_inv.chain_id),
                ));
                return false;
            };
            if chain_snapshot.status == ChainStatus::Stopped {
                outcome = Err(CrewError::conflict(
                    "chain_stopped",
                    "chain has been stopped by the operator",
                ));
                return false;
            }
            for aid in &explicit_artifacts {
                if !crew.artifacts.contains_key(aid) {
                    outcome = Err(CrewError::bad(
                        "unknown_artifact",
                        format!("unknown artifact '{aid}'"),
                    ));
                    return false;
                }
            }
            let mut attached = explicit_artifacts.clone();
            for aid in &sender_inv.artifacts {
                if !attached.contains(aid) {
                    attached.push(aid.clone());
                }
            }

            match kind {
                CrewMessageKind::Reply | CrewMessageKind::Result => {
                    let (eff_kind, eff_to) = if let Some(ref ask_id) = sender_inv.fulfills_ask_id {
                        let asker = crew
                            .ask_waits
                            .get(ask_id)
                            .map(|w| w.asker_member.clone())
                            .unwrap_or_else(|| "user".to_string());
                        (CrewMessageKind::Reply, vec![asker])
                    } else {
                        let dest = if targets.is_empty() {
                            vec!["user".to_string()]
                        } else {
                            targets.clone()
                        };
                        (CrewMessageKind::Result, dest)
                    };
                    let msg_seq = crew.alloc_seq();
                    let msg = CrewMessage {
                        id: format!("msg-{msg_seq}"),
                        seq: msg_seq,
                        author: author.clone(),
                        to: eff_to,
                        reply_to: Some(sender_inv.trigger_message.clone()),
                        kind: eff_kind,
                        body: body.clone(),
                        artifacts: attached,
                        invocation: Some(inv_id.to_string()),
                        chain_id: sender_inv.chain_id.clone(),
                        created_at: now,
                        metrics: None,
                    };
                    if let Some(inv) = crew.invocation_mut(inv_id) {
                        inv.explicit_reply_message = Some(msg.id.clone());
                        inv.result_message = Some(msg.id.clone());
                    }
                    crew.messages.push(msg.clone());
                    let paused = crew.auto_paused;
                    crew.bump_version();
                    outcome = Ok(AgentSayResult {
                        message: msg,
                        invocations: Vec::new(),
                        ask_waits: Vec::new(),
                        paused,
                        chain_hops_used: chain_snapshot.autonomous_hops_used,
                        chain_hops_limit: chain_snapshot.autonomous_hops_limit,
                    });
                    true
                }
                CrewMessageKind::Ask => {
                    if chain_snapshot.status == ChainStatus::BudgetExhausted {
                        // The limit notice is already in the chat: reject without
                        // posting it a second time on every retried hop.
                        outcome = Err(CrewError::conflict(
                            "budget_exhausted",
                            "autonomous hop budget exhausted; the operator may continue the dialogue manually",
                        ));
                        return false;
                    }
                    if targets.is_empty() {
                        outcome = Err(CrewError::bad(
                            "empty_target",
                            "--ask requires at least one target member in 'to'",
                        ));
                        return false;
                    }
                    for t in &targets {
                        if t == &author {
                            outcome = Err(CrewError::bad(
                                "self_target",
                                format!("member '@{author}' cannot ask itself"),
                            ));
                            return false;
                        }
                        if t == "user" || !st.nodes.contains_key(t) {
                            outcome = Err(CrewError::bad(
                                "unknown_member",
                                format!("unknown crew member '{t}'"),
                            ));
                            return false;
                        }
                        let qlen = crew.queues.get(t).map_or(0, Vec::len);
                        if qlen >= crew.config.max_queue_per_member {
                            outcome = Err(CrewError::conflict(
                                "queue_full",
                                format!(
                                    "member '@{t}' queue is full ({}/{})",
                                    qlen, crew.config.max_queue_per_member
                                ),
                            ));
                            return false;
                        }
                        if let Some(cycle) = crew.detect_ask_cycle(&author, t) {
                            let rendered = cycle
                                .iter()
                                .map(|m| format!("@{m}"))
                                .collect::<Vec<_>>()
                                .join(" → ");
                            outcome = Err(CrewError::conflict(
                                "cycle_detected",
                                format!("обнаружен цикл ожидания: {rendered}"),
                            ));
                            return false;
                        }
                    }
                    let next_depth = sender_inv.ask_depth.saturating_add(1);
                    if next_depth > crew.config.max_ask_depth {
                        outcome = Err(CrewError::conflict(
                            "ask_depth_exceeded",
                            format!(
                                "ask nesting depth limit exceeded ({next_depth}/{})",
                                crew.config.max_ask_depth
                            ),
                        ));
                        return false;
                    }
                    // Decision #7: fan-out --ask to N targets consumes N hops and
                    // reserves exactly 1 slot for the combined ask-resume barrier.
                    let n = targets.len() as u32;
                    let needs_resume_reserve = u32::from(!sender_inv.reserved_ask_resume);
                    let projected = chain_snapshot
                        .autonomous_hops_used
                        .saturating_add(chain_snapshot.reserved_ask_resumes)
                        .saturating_add(n)
                        .saturating_add(needs_resume_reserve);
                    if projected > chain_snapshot.autonomous_hops_limit {
                        let sys_seq = crew.alloc_seq();
                        crew.messages.push(CrewMessage {
                            id: format!("msg-{sys_seq}"),
                            seq: sys_seq,
                            author: "system".to_string(),
                            to: Vec::new(),
                            reply_to: None,
                            kind: CrewMessageKind::System,
                            body: format!(
                                "Достигнут лимит автономных переходов цепочки ({}/{}). Оператор может продолжить диалог вручную.",
                                chain_snapshot.autonomous_hops_used,
                                chain_snapshot.autonomous_hops_limit
                            ),
                            artifacts: Vec::new(),
                            invocation: Some(inv_id.to_string()),
                            chain_id: sender_inv.chain_id.clone(),
                            created_at: now,
                            metrics: None,
                        });
                        if let Some(ch) = crew.chains.get_mut(&sender_inv.chain_id) {
                            ch.status = ChainStatus::BudgetExhausted;
                            ch.updated_at = Some(now);
                        }
                        crew.bump_version();
                        outcome = Err(CrewError::conflict(
                            "budget_exhausted",
                            format!(
                                "autonomous hop budget exhausted ({}/{} used, {} reserved, need {})",
                                chain_snapshot.autonomous_hops_used,
                                chain_snapshot.autonomous_hops_limit,
                                chain_snapshot.reserved_ask_resumes,
                                n + needs_resume_reserve
                            ),
                        ));
                        return true;
                    }

                    let paused = crew.auto_paused;
                    let msg_seq = crew.alloc_seq();
                    let msg_id = format!("msg-{msg_seq}");
                    let msg = CrewMessage {
                        id: msg_id.clone(),
                        seq: msg_seq,
                        author: author.clone(),
                        to: targets.clone(),
                        reply_to: Some(sender_inv.trigger_message.clone()),
                        kind: CrewMessageKind::Ask,
                        body: body.clone(),
                        artifacts: attached.clone(),
                        invocation: Some(inv_id.to_string()),
                        chain_id: sender_inv.chain_id.clone(),
                        created_at: now,
                        metrics: None,
                    };

                    let mut created_invs = Vec::with_capacity(targets.len());
                    let mut created_waits = Vec::with_capacity(targets.len());
                    for t in &targets {
                        let node = &st.nodes[t];
                        let ask_seq = crew.alloc_seq();
                        let ask_id = format!("ask-{ask_seq}");
                        let child_seq = crew.alloc_seq();
                        let child_id = format!("inv-{child_seq}");
                        let child_inv = CrewInvocation {
                            id: child_id.clone(),
                            seq: child_seq,
                            member: t.clone(),
                            attempt_nonce: None,
                            trigger: InvocationTrigger::Ask,
                            trigger_message: msg_id.clone(),
                            initiated_by: author.clone(),
                            parent_invocation: Some(inv_id.to_string()),
                            fulfills_ask_id: Some(ask_id.clone()),
                            chain_id: sender_inv.chain_id.clone(),
                            hop_index: sender_inv.hop_index.saturating_add(1),
                            ask_depth: next_depth,
                            fresh_session: false,
                            paused_by_gate: paused,
                            status: InvocationStatus::Queued,
                            harness: node.harness.clone(),
                            model: node.model.clone(),
                            input_artifacts: attached.clone(),
                            artifacts: Vec::new(),
                            result_message: None,
                            error: None,
                            queued_at: now,
                            started_at: None,
                            ended_at: None,
                            tokens: None,
                            cost_usd: None,
                            wait_for_parent_finish: true,
                            explicit_reply_message: None,
                            ask_resume_waits: Vec::new(),
                            reserved_ask_resume: false,
            team_updates: None,
                        };
                        let wait = AskWait {
                            id: ask_id.clone(),
                            chain_id: sender_inv.chain_id.clone(),
                            asker_member: author.clone(),
                            asker_invocation: inv_id.to_string(),
                            ask_message_id: msg_id.clone(),
                            ask_depth: next_depth,
                            target_member: t.clone(),
                            target_invocation: child_id.clone(),
                            status: AskWaitStatus::Waiting,
                            reply_message_id: None,
                            reply_summary: None,
                            reply_artifacts: Vec::new(),
                            created_at: now,
                            resolved_at: None,
                        };
                        crew.queues.entry(t.clone()).or_default().push(child_id);
                        crew.invocations.push(child_inv.clone());
                        crew.ask_waits.insert(ask_id, wait.clone());
                        created_invs.push(child_inv);
                        created_waits.push(wait);
                    }

                    if let Some(inv) = crew.invocation_mut(inv_id) {
                        inv.reserved_ask_resume = true;
                    }
                    let hops_used = if let Some(ch) = crew.chains.get_mut(&sender_inv.chain_id) {
                        ch.autonomous_hops_used = ch.autonomous_hops_used.saturating_add(n);
                        ch.reserved_ask_resumes =
                            ch.reserved_ask_resumes.saturating_add(needs_resume_reserve);
                        ch.updated_at = Some(now);
                        ch.autonomous_hops_used
                    } else {
                        chain_snapshot.autonomous_hops_used + n
                    };
                    crew.messages.push(msg.clone());
                    crew.bump_version();
                    outcome = Ok(AgentSayResult {
                        message: msg,
                        invocations: created_invs,
                        ask_waits: created_waits,
                        paused,
                        chain_hops_used: hops_used,
                        chain_hops_limit: chain_snapshot.autonomous_hops_limit,
                    });
                    true
                }
                CrewMessageKind::Handoff => {
                    if chain_snapshot.status == ChainStatus::BudgetExhausted {
                        outcome = Err(CrewError::conflict(
                            "budget_exhausted",
                            "autonomous hop budget exhausted; the operator may continue the dialogue manually",
                        ));
                        return false;
                    }
                    if targets.is_empty() {
                        outcome = Err(CrewError::bad(
                            "empty_target",
                            "--handoff requires at least one target member in 'to'",
                        ));
                        return false;
                    }
                    if sender_inv.fulfills_ask_id.is_some() && targets.len() > 1 {
                        outcome = Err(CrewError::bad(
                            "multi_handoff_under_ask",
                            "cannot hand off an open ask to multiple targets",
                        ));
                        return false;
                    }
                    for t in &targets {
                        if t == &author {
                            outcome = Err(CrewError::bad(
                                "self_target",
                                format!("member '@{author}' cannot hand off to itself"),
                            ));
                            return false;
                        }
                        if t == "user" || !st.nodes.contains_key(t) {
                            outcome = Err(CrewError::bad(
                                "unknown_member",
                                format!("unknown crew member '{t}'"),
                            ));
                            return false;
                        }
                        let qlen = crew.queues.get(t).map_or(0, Vec::len);
                        if qlen >= crew.config.max_queue_per_member {
                            outcome = Err(CrewError::conflict(
                                "queue_full",
                                format!(
                                    "member '@{t}' queue is full ({}/{})",
                                    qlen, crew.config.max_queue_per_member
                                ),
                            ));
                            return false;
                        }
                        if crew.detect_handoff_loop(&sender_inv.chain_id, &author, t) {
                            let sys_seq = crew.alloc_seq();
                            crew.messages.push(CrewMessage {
                                id: format!("msg-{sys_seq}"),
                                seq: sys_seq,
                                author: "system".to_string(),
                                to: Vec::new(),
                                reply_to: None,
                                kind: CrewMessageKind::System,
                                body: format!(
                                    "Обнаружен повторяющийся handoff-пинг-понг @{author} → @{t} в цепочке {}.",
                                    sender_inv.chain_id
                                ),
                                artifacts: Vec::new(),
                                invocation: Some(inv_id.to_string()),
                                chain_id: sender_inv.chain_id.clone(),
                                created_at: now,
                                metrics: None,
                            });
                            crew.bump_version();
                            outcome = Err(CrewError::conflict(
                                "handoff_loop_detected",
                                format!("handoff loop detected between @{author} and @{t}"),
                            ));
                            return true;
                        }
                    }

                    let n = targets.len() as u32;
                    let projected = chain_snapshot
                        .autonomous_hops_used
                        .saturating_add(chain_snapshot.reserved_ask_resumes)
                        .saturating_add(n);
                    if projected > chain_snapshot.autonomous_hops_limit {
                        let sys_seq = crew.alloc_seq();
                        crew.messages.push(CrewMessage {
                            id: format!("msg-{sys_seq}"),
                            seq: sys_seq,
                            author: "system".to_string(),
                            to: Vec::new(),
                            reply_to: None,
                            kind: CrewMessageKind::System,
                            body: format!(
                                "Достигнут лимит автономных переходов цепочки ({}/{}). Оператор может продолжить диалог вручную.",
                                chain_snapshot.autonomous_hops_used,
                                chain_snapshot.autonomous_hops_limit
                            ),
                            artifacts: Vec::new(),
                            invocation: Some(inv_id.to_string()),
                            chain_id: sender_inv.chain_id.clone(),
                            created_at: now,
                            metrics: None,
                        });
                        if let Some(ch) = crew.chains.get_mut(&sender_inv.chain_id) {
                            ch.status = ChainStatus::BudgetExhausted;
                            ch.updated_at = Some(now);
                        }
                        crew.bump_version();
                        outcome = Err(CrewError::conflict(
                            "budget_exhausted",
                            format!(
                                "autonomous hop budget exhausted ({}/{})",
                                chain_snapshot.autonomous_hops_used,
                                chain_snapshot.autonomous_hops_limit
                            ),
                        ));
                        return true;
                    }

                    let paused = crew.auto_paused;
                    let msg_seq = crew.alloc_seq();
                    let msg_id = format!("msg-{msg_seq}");
                    let msg = CrewMessage {
                        id: msg_id.clone(),
                        seq: msg_seq,
                        author: author.clone(),
                        to: targets.clone(),
                        reply_to: Some(sender_inv.trigger_message.clone()),
                        kind: CrewMessageKind::Handoff,
                        body: body.clone(),
                        artifacts: attached.clone(),
                        invocation: Some(inv_id.to_string()),
                        chain_id: sender_inv.chain_id.clone(),
                        created_at: now,
                        metrics: None,
                    };

                    // Transfer fulfills_ask_id when handing off a single consultation.
                    let transferred_ask = if targets.len() == 1 {
                        crew.invocation_mut(inv_id)
                            .and_then(|i| i.fulfills_ask_id.take())
                    } else {
                        None
                    };

                    let mut created_invs = Vec::with_capacity(targets.len());
                    for t in &targets {
                        let node = &st.nodes[t];
                        let child_seq = crew.alloc_seq();
                        let child_id = format!("inv-{child_seq}");
                        let child_inv = CrewInvocation {
                            id: child_id.clone(),
                            seq: child_seq,
                            member: t.clone(),
                            attempt_nonce: None,
                            trigger: InvocationTrigger::Handoff,
                            trigger_message: msg_id.clone(),
                            initiated_by: author.clone(),
                            parent_invocation: Some(inv_id.to_string()),
                            fulfills_ask_id: transferred_ask.clone(),
                            chain_id: sender_inv.chain_id.clone(),
                            hop_index: sender_inv.hop_index.saturating_add(1),
                            ask_depth: sender_inv.ask_depth,
                            fresh_session: false,
                            paused_by_gate: paused,
                            status: InvocationStatus::Queued,
                            harness: node.harness.clone(),
                            model: node.model.clone(),
                            input_artifacts: attached.clone(),
                            artifacts: Vec::new(),
                            result_message: None,
                            error: None,
                            queued_at: now,
                            started_at: None,
                            ended_at: None,
                            tokens: None,
                            cost_usd: None,
                            wait_for_parent_finish: true,
                            explicit_reply_message: None,
                            ask_resume_waits: Vec::new(),
                            reserved_ask_resume: false,
            team_updates: None,
                        };
                        if let Some(ref ask_id) = transferred_ask {
                            if let Some(wait) = crew.ask_waits.get_mut(ask_id) {
                                wait.target_member = t.clone();
                                wait.target_invocation = child_id.clone();
                            }
                        }
                        crew.queues.entry(t.clone()).or_default().push(child_id);
                        crew.invocations.push(child_inv.clone());
                        created_invs.push(child_inv);
                    }

                    let hops_used = if let Some(ch) = crew.chains.get_mut(&sender_inv.chain_id) {
                        ch.autonomous_hops_used = ch.autonomous_hops_used.saturating_add(n);
                        ch.updated_at = Some(now);
                        ch.autonomous_hops_used
                    } else {
                        chain_snapshot.autonomous_hops_used + n
                    };
                    crew.messages.push(msg.clone());
                    crew.bump_version();
                    outcome = Ok(AgentSayResult {
                        message: msg,
                        invocations: created_invs,
                        ask_waits: Vec::new(),
                        paused,
                        chain_hops_used: hops_used,
                        chain_hops_limit: chain_snapshot.autonomous_hops_limit,
                    });
                    true
                }
                CrewMessageKind::User | CrewMessageKind::System => {
                    unreachable!("validated above")
                }
            }
        });

        if outcome.is_ok() {
            self.wake();
        }
        outcome
    }

    /// Scoped agent publishes a file artifact into `tasks/<member>/<nonce>/published/<name>`.
    pub fn publish_artifact(
        &self,
        claims: &AgentClaims,
        raw_name: &str,
        kind: &str,
        description: Option<String>,
        data: &[u8],
    ) -> Result<CrewArtifact, CrewError> {
        if data.len() > MAX_CREW_ARTIFACT_BYTES {
            return Err(CrewError::PayloadTooLarge {
                code: "artifact_too_large",
                message: format!("artifact exceeds {} bytes limit", MAX_CREW_ARTIFACT_BYTES),
            });
        }
        let name = raw_name.trim();
        if name.is_empty()
            || name.len() > 128
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.contains('\0')
        {
            return Err(CrewError::bad(
                "invalid_artifact_name",
                "artifact name must be a single safe filename (1..=128 chars, no path separators)",
            ));
        }
        let kind = match kind.trim() {
            "" => "file",
            k @ ("document" | "log" | "diff" | "file" | "output") => k,
            other => {
                return Err(CrewError::bad(
                    "invalid_artifact_kind",
                    format!("unsupported artifact kind '{other}'"),
                ))
            }
        };
        let Some(inv_id) = claims.invocation_id.as_deref() else {
            return Err(CrewError::forbidden(
                "missing_invocation_claim",
                "agent token is not bound to a Crew invocation",
            ));
        };
        let member = claims.node_id.clone();

        let (run_dir, nonce) = self.emitter.read(|st| {
            let Some(crew) = st.crew.as_ref() else {
                return Err(CrewError::bad("not_crew", "run is not a Crew"));
            };
            let Some(inv) = crew.invocation(inv_id) else {
                return Err(CrewError::forbidden(
                    "unknown_invocation",
                    format!("invocation '{inv_id}' not found"),
                ));
            };
            if inv.member != member || !inv.status.is_running() {
                return Err(CrewError::forbidden(
                    "inactive_invocation",
                    format!("invocation '{inv_id}' is not actively running for '@{member}'"),
                ));
            }
            let nonce = inv.attempt_nonce.clone().ok_or_else(|| {
                CrewError::conflict(
                    "attempt_not_ready",
                    "invocation has not claimed an attempt directory yet",
                )
            })?;
            let run_dir = st.out_dir.clone().ok_or_else(|| {
                CrewError::Internal("crew run has no artifact directory".to_string())
            })?;
            Ok((run_dir, nonce))
        })?;

        let dirs = crate::artifacts::RunDirs::open(run_dir.clone());
        let pub_dir = dirs.attempt_dir(&member, &nonce).join("published");
        std::fs::create_dir_all(&pub_dir)
            .map_err(|e| CrewError::Internal(format!("creating published dir: {e}")))?;

        static PUBLISH_TICKET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let ticket = PUBLISH_TICKET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = pub_dir.join(format!(".publish.{}.{}.tmp", std::process::id(), ticket));
        std::fs::write(&tmp, data)
            .map_err(|e| CrewError::Internal(format!("writing artifact: {e}")))?;
        let final_name = commit_published(&pub_dir, name, &tmp).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            CrewError::Internal(format!("committing artifact: {e}"))
        })?;
        let dest = pub_dir.join(&final_name);

        let rel_path = dest
            .strip_prefix(&run_dir)
            .unwrap_or(&dest)
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let now = now_secs();
        let mut created: Option<CrewArtifact> = None;

        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                return false;
            };
            let seq = crew.alloc_seq();
            let art_id = format!("art-{seq}");
            let record = build_artifact_record(
                art_id.clone(),
                final_name.clone(),
                rel_path.clone(),
                kind,
                data,
                &member,
                inv_id,
                &nonce,
                description.clone().filter(|d| !d.trim().is_empty()),
                now,
            );
            crew.artifacts.insert(art_id.clone(), record.clone());
            if let Some(inv) = crew.invocation_mut(inv_id) {
                inv.artifacts.push(art_id);
            }
            crew.bump_version();
            created = Some(record);
            true
        });

        created.ok_or_else(|| CrewError::Internal("failed to register artifact".into()))
    }

    /// Pause or resume autonomous inter-agent communication (§4.2.5).
    pub fn set_paused(&self, paused: bool) -> Result<(bool, usize, u64), CrewError> {
        let mut resumed = 0usize;
        let mut version = 0u64;
        let mut ok = false;
        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                return false;
            };
            ok = true;
            crew.auto_paused = paused;
            if !paused {
                for inv in &mut crew.invocations {
                    if inv.status == InvocationStatus::Queued && inv.paused_by_gate {
                        inv.paused_by_gate = false;
                        resumed += 1;
                    }
                }
            }
            version = crew.bump_version();
            true
        });
        if !ok {
            return Err(CrewError::bad("not_crew", "run is not a Crew"));
        }
        if !paused {
            self.wake();
        }
        Ok((paused, resumed, version))
    }

    /// Stop a single invocation (§4.2.5).
    pub fn stop_invocation(&self, inv_id: &str) -> Result<CrewInvocation, CrewError> {
        let now = now_secs();
        let mut signal_members: Vec<String> = Vec::new();
        let mut outcome: Result<CrewInvocation, CrewError> =
            Err(CrewError::Internal("uninitialized".into()));

        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                outcome = Err(CrewError::bad("not_crew", "run is not a Crew"));
                return false;
            };
            let Some(current) = crew.invocation(inv_id).cloned() else {
                outcome = Err(CrewError::not_found(
                    "unknown_invocation",
                    format!("no invocation '{inv_id}'"),
                ));
                return false;
            };
            if current.status.is_terminal() {
                outcome = Err(CrewError::conflict(
                    "already_terminal",
                    format!(
                        "invocation '{inv_id}' is already {}",
                        current.status.as_str()
                    ),
                ));
                return false;
            }
            match current.status {
                InvocationStatus::Queued => {
                    if let Some(q) = crew.queues.get_mut(&current.member) {
                        q.retain(|id| id != inv_id);
                    }
                    if let Some(inv) = crew.invocation_mut(inv_id) {
                        inv.status = InvocationStatus::Cancelled;
                        inv.ended_at = Some(now);
                        inv.error = Some("stopped by operator".to_string());
                    }
                    if let Some(ref ask_id) = current.fulfills_ask_id {
                        resolve_ask_wait_and_check_barrier(
                            st,
                            ask_id,
                            AskWaitStatus::Stopped,
                            None,
                            Some(format!(
                                "@{} invocation stopped by operator",
                                current.member
                            )),
                            Vec::new(),
                            now,
                        );
                    }
                    if let Some(crew) = st.crew.as_mut() {
                        crew.refresh_chain_status(&current.chain_id, now);
                        crew.bump_version();
                        outcome = Ok(crew.invocation(inv_id).cloned().unwrap_or(current));
                    }
                    true
                }
                InvocationStatus::WaitingReply => {
                    // Cancel child AskWaits owned by this invocation and release its reserve.
                    let child_waits: Vec<String> = crew
                        .ask_waits
                        .values()
                        .filter(|w| {
                            w.asker_invocation == inv_id && w.status == AskWaitStatus::Waiting
                        })
                        .map(|w| w.id.clone())
                        .collect();
                    for wid in child_waits {
                        if let Some(w) = crew.ask_waits.get_mut(&wid) {
                            w.status = AskWaitStatus::Cancelled;
                            w.resolved_at = Some(now);
                        }
                    }
                    if current.reserved_ask_resume {
                        if let Some(ch) = crew.chains.get_mut(&current.chain_id) {
                            ch.reserved_ask_resumes = ch.reserved_ask_resumes.saturating_sub(1);
                        }
                    }
                    if let Some(inv) = crew.invocation_mut(inv_id) {
                        inv.status = InvocationStatus::Stopped;
                        inv.reserved_ask_resume = false;
                        inv.ended_at = Some(now);
                        inv.error = Some("stopped by operator while waiting for replies".into());
                    }
                    if let Some(ref ask_id) = current.fulfills_ask_id {
                        resolve_ask_wait_and_check_barrier(
                            st,
                            ask_id,
                            AskWaitStatus::Stopped,
                            None,
                            Some(format!("@{} stopped by operator", current.member)),
                            Vec::new(),
                            now,
                        );
                    }
                    if let Some(crew) = st.crew.as_mut() {
                        crew.refresh_chain_status(&current.chain_id, now);
                        crew.bump_version();
                        outcome = Ok(crew.invocation(inv_id).cloned().unwrap_or(current));
                    }
                    true
                }
                InvocationStatus::Running | InvocationStatus::WaitingOperator => {
                    signal_members.push(current.member.clone());
                    outcome = Ok(current);
                    false
                }
                _ => false,
            }
        });

        for member in signal_members {
            self.tracked.stop_node(&member);
        }
        self.wake();
        outcome
    }

    /// Stop an entire chain from its root message (§4.2.5).
    pub fn stop_chain(&self, chain_id: &str) -> Result<(CrewChain, Vec<String>), CrewError> {
        let now = now_secs();
        let mut signal_members: Vec<String> = Vec::new();
        let mut outcome: Result<(CrewChain, Vec<String>), CrewError> =
            Err(CrewError::Internal("uninitialized".into()));

        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                outcome = Err(CrewError::bad("not_crew", "run is not a Crew"));
                return false;
            };
            if !crew.chains.contains_key(chain_id) {
                outcome = Err(CrewError::not_found(
                    "unknown_chain",
                    format!("no chain '{chain_id}'"),
                ));
                return false;
            }
            let mut stopped_invs = Vec::new();
            let mut queued_to_drop: HashSet<String> = HashSet::new();
            for inv in &mut crew.invocations {
                if inv.chain_id != chain_id || inv.status.is_terminal() {
                    continue;
                }
                stopped_invs.push(inv.id.clone());
                match inv.status {
                    InvocationStatus::Queued => {
                        queued_to_drop.insert(inv.id.clone());
                        inv.status = InvocationStatus::Cancelled;
                        inv.ended_at = Some(now);
                        inv.error = Some("chain stopped by operator".to_string());
                    }
                    InvocationStatus::WaitingReply => {
                        inv.status = InvocationStatus::Stopped;
                        inv.reserved_ask_resume = false;
                        inv.ended_at = Some(now);
                        inv.error = Some("chain stopped by operator".to_string());
                    }
                    InvocationStatus::Running | InvocationStatus::WaitingOperator => {
                        signal_members.push(inv.member.clone());
                    }
                    _ => {}
                }
            }
            for q in crew.queues.values_mut() {
                q.retain(|id| !queued_to_drop.contains(id));
            }
            for w in crew.ask_waits.values_mut() {
                if w.chain_id == chain_id && w.status == AskWaitStatus::Waiting {
                    w.status = AskWaitStatus::Stopped;
                    w.resolved_at = Some(now);
                }
            }
            let ch = crew.chains.get_mut(chain_id).expect("checked");
            ch.status = ChainStatus::Stopped;
            ch.reserved_ask_resumes = 0;
            ch.updated_at = Some(now);
            let chain_copy = ch.clone();

            let msg_seq = crew.alloc_seq();
            crew.messages.push(CrewMessage {
                id: format!("msg-{msg_seq}"),
                seq: msg_seq,
                author: "system".to_string(),
                to: Vec::new(),
                reply_to: None,
                kind: CrewMessageKind::System,
                body: "Цепочка остановлена оператором.".to_string(),
                artifacts: Vec::new(),
                invocation: None,
                chain_id: chain_id.to_string(),
                created_at: now,
                metrics: None,
            });
            crew.bump_version();
            outcome = Ok((chain_copy, stopped_invs));
            true
        });

        for member in signal_members {
            self.tracked.stop_node(&member);
        }
        self.wake();
        outcome
    }

    /// Clear a member's session handle without deleting history or artifacts (§4.2.5).
    pub fn reset_member_session(&self, member: &str) -> Result<(), CrewError> {
        let mut outcome: Result<(), CrewError> = Err(CrewError::Internal("uninitialized".into()));
        self.emitter.mutate_control_if_changed(|st| {
            let Some(node) = st.nodes.get_mut(member) else {
                outcome = Err(CrewError::not_found(
                    "unknown_member",
                    format!("no crew member '{member}'"),
                ));
                return false;
            };
            if node.status.is_active() {
                outcome = Err(CrewError::conflict(
                    "member_active",
                    format!("member '@{member}' is currently active — stop it first"),
                ));
                return false;
            }
            node.session = None;
            if let Some(crew) = st.crew.as_mut() {
                crew.bump_version();
            }
            outcome = Ok(());
            true
        });
        outcome
    }

    /// Execute one claimed invocation end-to-end.
    async fn execute_invocation(self: &Arc<Self>, member: &str, inv_id: &str) {
        let stop = self.tracked.crew_stop_set(member);
        let mut guard = MemberGuard {
            coord: self.clone(),
            member: member.to_string(),
            armed: true,
        };

        // 1. Wait for parent turn to finish (ask/handoff) so output.md and
        //    changes.diff are finalized and shared cwd does not race.
        let wait_parent = self.emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(inv_id))
                .and_then(|i| {
                    i.wait_for_parent_finish
                        .then(|| i.parent_invocation.clone())
                        .flatten()
                })
        });
        if let Some(parent_id) = wait_parent {
            loop {
                let notified = self.parent_done.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let parent_still_running = self.emitter.read(|st| {
                    st.crew
                        .as_ref()
                        .and_then(|c| c.invocation(&parent_id))
                        .is_some_and(|p| p.status.is_running())
                });
                if !parent_still_running || stop.is_fired() {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = stop.fired() => break,
                    _ = notified => {}
                }
            }
            // Merge any finalized artifacts (`output.md`, `changes.diff`, `published/*`)
            // from parent into this invocation's `input_artifacts`.
            self.emitter.mutate_control_if_changed(|st| {
                let Some(crew) = st.crew.as_mut() else {
                    return false;
                };
                let parent_arts = crew
                    .invocation(&parent_id)
                    .map(|p| p.artifacts.clone())
                    .unwrap_or_default();
                let Some(inv) = crew.invocation_mut(inv_id) else {
                    return false;
                };
                let mut added = false;
                for aid in parent_arts {
                    if !inv.input_artifacts.contains(&aid) {
                        inv.input_artifacts.push(aid);
                        added = true;
                    }
                }
                added
            });
        }

        if stop.is_fired() {
            self.settle_invocation_failure(
                member,
                inv_id,
                TaskStatus::Stopped,
                InvocationStatus::Stopped,
                if stop.is_shutdown() {
                    "interrupted by zori shutdown".to_string()
                } else {
                    "stopped by operator".to_string()
                },
            );
            guard.release();
            return;
        }

        let Some(task) = self.tracked.task(member) else {
            self.settle_invocation_failure(
                member,
                inv_id,
                TaskStatus::Stopped,
                InvocationStatus::Cancelled,
                "member removed from crew".to_string(),
            );
            guard.release();
            return;
        };
        let flow = self.tracked.effective_flow();
        let conn = match crate::runner::connector_for(&flow, &task) {
            Ok(c) => c,
            Err(e) => {
                self.settle_invocation_failure(
                    member,
                    inv_id,
                    TaskStatus::Failed,
                    InvocationStatus::Failed,
                    format!("resolving harness '{}': {e:#}", task.harness),
                );
                guard.release();
                return;
            }
        };
        let read_only = is_member_read_only(&flow, &task, &conn);
        let cwd_path = if task.workspace == Some(Workspace::Task) {
            self.tracked.art.dirs.work_dir(&task.id)
        } else {
            task.cwd
                .as_deref()
                .or(flow.cwd.as_deref())
                .map(crate::artifacts::absolute)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
        };
        let cwd_lock = self.cwd_lock_for(&cwd_path);
        let settings =
            crate::runner::supervision_settings(&flow, &task, self.tracked.is_unattended());
        let permission_mode = crate::runner::effective_permission_mode(&flow, &task);

        #[allow(dead_code)]
        enum CwdGuard {
            Read(tokio::sync::OwnedRwLockReadGuard<()>),
            Write(tokio::sync::OwnedRwLockWriteGuard<()>),
        }
        let acquire_cwd =
            |lock: Arc<tokio::sync::RwLock<()>>, ro: bool, stop: &crate::runner::StopSet| {
                let stop = stop.clone();
                async move {
                    if ro {
                        tokio::select! {
                            biased;
                            _ = stop.fired() => None,
                            g = lock.read_owned() => Some(CwdGuard::Read(g)),
                        }
                    } else {
                        tokio::select! {
                            biased;
                            _ = stop.fired() => None,
                            g = lock.write_owned() => Some(CwdGuard::Write(g)),
                        }
                    }
                }
            };

        let mut cwd_guard = match acquire_cwd(cwd_lock.clone(), read_only, &stop).await {
            Some(g) => Some(g),
            None => {
                self.settle_invocation_failure(
                    member,
                    inv_id,
                    TaskStatus::Stopped,
                    InvocationStatus::Stopped,
                    if stop.is_shutdown() {
                        "interrupted by zori shutdown".to_string()
                    } else {
                        "stopped by operator".to_string()
                    },
                );
                guard.release();
                return;
            }
        };

        // Determine native resume vs fresh session (§5.3).
        let (inv_snap, node_session) = self.emitter.read(|st| {
            let inv = st.crew.as_ref().and_then(|c| c.invocation(inv_id)).cloned();
            let sess = st.nodes.get(member).and_then(|n| n.session.clone());
            (inv, sess)
        });
        let Some(inv_snap) = inv_snap else {
            drop(cwd_guard);
            guard.release();
            return;
        };

        let mut use_native_resume = !inv_snap.fresh_session
            && !conn.transcript_chat
            && crate::runner::resumable(&node_session)
            && !matches!(
                node_session,
                Some(SessionRef::Opaque { .. } | SessionRef::Transcript { .. })
            );
        let mut resume_fallback_used = false;
        let mut nudges_left = settings.nudges;
        let mut retries_left = settings.retry;
        let mut auto_answers_left: u32 = 1;
        let mut override_message: Option<String> = None;
        let mut next_nonce_hint = if self
            .tracked
            .art
            .manifest
            .snapshot()
            .tasks
            .get(member)
            .is_none_or(|e| e.attempts.is_empty())
        {
            "r0".to_string()
        } else {
            format!("t{}", now_secs())
        };

        let final_outcome = loop {
            if cwd_guard.is_none() {
                cwd_guard = acquire_cwd(cwd_lock.clone(), read_only, &stop).await;
                if cwd_guard.is_none() {
                    break Err((
                        TaskStatus::Stopped,
                        InvocationStatus::Stopped,
                        if stop.is_shutdown() {
                            "interrupted by zori shutdown".to_string()
                        } else {
                            "stopped by operator".to_string()
                        },
                    ));
                }
            }

            let cur_session = self
                .emitter
                .read(|st| st.nodes.get(member).and_then(|n| n.session.clone()));
            let state_snap = self.emitter.persistence_snapshot();
            let inv_cur = state_snap
                .crew
                .as_ref()
                .and_then(|c| c.invocation(inv_id))
                .cloned()
                .unwrap_or_else(|| inv_snap.clone());

            let turn_input = if use_native_resume {
                if let Some(sess) = cur_session.clone() {
                    let emitter_for_msg = self.emitter.clone();
                    let flow_c = flow.clone();
                    let inv_c = inv_cur.clone();
                    let override_c = override_message.take();
                    let msg_factory: crate::runner::core::PromptFactory<'_> =
                        Box::new(move |ctx| {
                            async move {
                                if let Some(m) = override_c {
                                    return Ok(m);
                                }
                                let st = emitter_for_msg.persistence_snapshot();
                                render_resume_prompt(
                                    &st,
                                    &flow_c,
                                    &inv_c,
                                    &ctx.cwd.display().to_string(),
                                )
                            }
                            .boxed()
                        });
                    TurnInput::Resume {
                        session: sess,
                        message: msg_factory,
                        transcript_source_node: None,
                        allow_transcript_replay: false,
                        reset_policy: ResetPolicy::CrewKeepHistory,
                        fresh_execution: false,
                    }
                } else {
                    use_native_resume = false;
                    let emitter_for_p = self.emitter.clone();
                    let flow_c = flow.clone();
                    let task_c = task.clone();
                    let conn_c = conn.clone();
                    let inv_c = inv_cur.clone();
                    let settings_c = settings;
                    let session_mode = if is_connector_resumable(&conn) {
                        "fresh"
                    } else {
                        "stateless (rolling context)"
                    };
                    let override_c = override_message.take();
                    let prompt_factory: crate::runner::core::PromptFactory<'_> =
                        Box::new(move |ctx| {
                            async move {
                                let st = emitter_for_p.persistence_snapshot();
                                let prompt = render_fresh_prompt(
                                    &st,
                                    &flow_c,
                                    &task_c,
                                    &conn_c,
                                    &inv_c,
                                    &ctx.cwd.display().to_string(),
                                    Some(&settings_c),
                                    session_mode,
                                )?;
                                Ok(append_operator_answer(prompt, override_c))
                            }
                            .boxed()
                        });
                    TurnInput::Fresh {
                        prompt: prompt_factory,
                        reset_policy: ResetPolicy::CrewKeepHistory,
                    }
                }
            } else {
                let emitter_for_p = self.emitter.clone();
                let flow_c = flow.clone();
                let task_c = task.clone();
                let conn_c = conn.clone();
                let inv_c = inv_cur.clone();
                let settings_c = settings;
                let session_mode = if is_connector_resumable(&conn) {
                    "fresh"
                } else {
                    "stateless (rolling context)"
                };
                let override_c = override_message.take();
                let prompt_factory: crate::runner::core::PromptFactory<'_> = Box::new(move |ctx| {
                    async move {
                        let st = emitter_for_p.persistence_snapshot();
                        let prompt = render_fresh_prompt(
                            &st,
                            &flow_c,
                            &task_c,
                            &conn_c,
                            &inv_c,
                            &ctx.cwd.display().to_string(),
                            Some(&settings_c),
                            session_mode,
                        )?;
                        Ok(append_operator_answer(prompt, override_c))
                    }
                    .boxed()
                });
                TurnInput::Fresh {
                    prompt: prompt_factory,
                    reset_policy: ResetPolicy::CrewKeepHistory,
                }
            };

            let core = self.tracked.execution_core(&self.emitter);
            let turn_res = core
                .execute_turn(TurnRequest {
                    task: &task,
                    conn: &conn,
                    input: turn_input,
                    nonce_hint: &next_nonce_hint,
                    workspace: WorkspaceStrategy::CrewShared {
                        capture_git_diff: !read_only,
                    },
                    token_grant: TokenGrant {
                        scopes: AgentScope::crew(),
                        depth: inv_cur.ask_depth,
                        invocation_id: Some(inv_id.to_string()),
                    },
                    extra_env: crate::runner::env_pairs(&conn, &task),
                    permission_mode,
                    supervision: Some(&settings),
                    supervise_failures: retries_left > 0 || nudges_left > 0,
                    stop: &stop,
                    invocation_id: Some(inv_id.to_string()),
                    write_output_md: true,
                })
                .await;

            let outcome = match turn_res {
                Ok(o) => o,
                Err(e) => {
                    if retries_left > 0 && !stop.is_fired() {
                        retries_left -= 1;
                        use_native_resume = false;
                        next_nonce_hint = format!("t{}", now_secs());
                        self.emitter.append_turn(
                            member,
                            Role::System,
                            format!("[watchdog] crew attempt error ({e:#}) — retrying ({retries_left} left)"),
                        );
                        continue;
                    }
                    break Err((
                        TaskStatus::Failed,
                        InvocationStatus::Failed,
                        format!("{e:#}"),
                    ));
                }
            };

            // §5.3: Single automatic fallback if native resume failed or ACP
            // had to recreate an expired session (`session_recreated == true`).
            let resume_session_broken = use_native_resume
                && !resume_fallback_used
                && !stop.is_fired()
                && (outcome.session_recreated
                    || (outcome.status == TaskStatus::Failed
                        && looks_like_session_error(&outcome.stderr)));
            if resume_session_broken {
                resume_fallback_used = true;
                use_native_resume = false;
                next_nonce_hint = format!("t{}", now_secs());
                self.emitter.mutate_control(|st| {
                    if let Some(n) = st.nodes.get_mut(member) {
                        n.session = None;
                    }
                });
                self.emitter.append_turn(
                    member,
                    Role::System,
                    "[crew] session expired, restarted with crew context".to_string(),
                );
                continue;
            }

            // Watchdog decisions (reuse ASK:, Nudge, Retry).
            match &outcome.verdict {
                Verdict::Ask(_)
                    if settings.unattended
                        && auto_answers_left > 0
                        && crate::runner::resumable(&outcome.session) =>
                {
                    auto_answers_left -= 1;
                    use_native_resume = true;
                    override_message = Some(crate::watchdog::AUTO_ANSWER.to_string());
                    next_nonce_hint = format!("t{}", now_secs());
                    self.emitter.append_turn(
                        member,
                        Role::System,
                        format!(
                            "[watchdog] question in unattended mode, auto-answering:\n{}",
                            crate::watchdog::AUTO_ANSWER
                        ),
                    );
                    continue;
                }
                Verdict::Ask(_) if outcome.status == TaskStatus::Waiting => {
                    // Release cwd_lock while waiting for human operator input!
                    cwd_guard = None;
                    self.emitter.mutate_control(|st| {
                        if let Some(crew) = st.crew.as_mut() {
                            if let Some(inv) = crew.invocation_mut(inv_id) {
                                inv.status = InvocationStatus::WaitingOperator;
                            }
                            crew.bump_version();
                        }
                    });
                    let Some(answer) = self
                        .tracked
                        .wait_for_answers(&self.emitter, member, settings.ask_timeout_secs, &stop)
                        .await
                    else {
                        let st_status = if stop.is_fired() {
                            TaskStatus::Stopped
                        } else {
                            TaskStatus::Failed
                        };
                        let inv_st = if stop.is_fired() {
                            InvocationStatus::Stopped
                        } else {
                            InvocationStatus::Failed
                        };
                        break Err((
                            st_status,
                            inv_st,
                            if stop.is_fired() {
                                "stopped while waiting for operator answer".to_string()
                            } else {
                                "timed out waiting for operator answer".to_string()
                            },
                        ));
                    };
                    self.emitter.mutate_control(|st| {
                        if let Some(crew) = st.crew.as_mut() {
                            if let Some(inv) = crew.invocation_mut(inv_id) {
                                inv.status = InvocationStatus::Running;
                            }
                            crew.bump_version();
                        }
                    });
                    use_native_resume = !conn.transcript_chat
                        && crate::runner::resumable(&outcome.session)
                        && !matches!(
                            outcome.session,
                            Some(SessionRef::Opaque { .. } | SessionRef::Transcript { .. })
                        );
                    override_message = Some(answer);
                    next_nonce_hint = format!("t{}", now_secs());
                    continue;
                }
                Verdict::Nudge(kind)
                    if nudges_left > 0
                        && !conn.transcript_chat
                        && crate::runner::resumable(&outcome.session) =>
                {
                    nudges_left -= 1;
                    use_native_resume = true;
                    override_message = Some(crate::watchdog::nudge_text(*kind).to_string());
                    next_nonce_hint = format!("t{}", now_secs());
                    self.emitter.append_turn(
                        member,
                        Role::System,
                        format!(
                            "[watchdog] the reply looks unfinished, nudging ({nudges_left} left):\n{}",
                            crate::watchdog::nudge_text(*kind)
                        ),
                    );
                    continue;
                }
                Verdict::Retry(reason) if retries_left > 0 && !stop.is_fired() => {
                    retries_left -= 1;
                    use_native_resume = false;
                    override_message = None;
                    next_nonce_hint = format!("t{}", now_secs());
                    self.emitter.append_turn(
                        member,
                        Role::System,
                        format!(
                            "[watchdog] attempt failed ({reason}) — retrying with fresh crew context ({retries_left} left)"
                        ),
                    );
                    continue;
                }
                _ => break Ok(outcome),
            }
        };

        // Release cwd_lock now that execution & diff capture are complete.
        drop(cwd_guard);

        match final_outcome {
            Ok(outcome) => self.finalize_invocation_outcome(member, inv_id, outcome),
            Err((task_status, inv_status, reason)) => {
                self.settle_invocation_failure(member, inv_id, task_status, inv_status, reason);
            }
        }
        guard.release();
    }

    fn release_member(&self, member: &str) {
        self.tracked.disarm(member);
        self.in_flight_members
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(member);
        self.parent_done.notify_waiters();
        self.wake();
    }

    fn settle_invocation_failure(
        &self,
        member: &str,
        inv_id: &str,
        task_status: TaskStatus,
        inv_status: InvocationStatus,
        reason: String,
    ) {
        let now = now_secs();
        self.emitter.mutate_control(|st| {
            if let Some(node) = st.nodes.get_mut(member) {
                node.status = task_status;
                node.finished_at = Some(now);
            }
            let Some(crew) = st.crew.as_mut() else {
                return;
            };
            let Some(inv) = crew.invocation(inv_id).cloned() else {
                return;
            };
            if let Some(inv_mut) = crew.invocation_mut(inv_id) {
                inv_mut.status = inv_status;
                inv_mut.ended_at = Some(now);
                inv_mut.error = Some(reason.clone());
            }
            let elapsed = inv.started_at.map(|s| now.saturating_sub(s)).unwrap_or(0);
            let msg_kind = if inv.fulfills_ask_id.is_some() {
                CrewMessageKind::Reply
            } else {
                CrewMessageKind::Result
            };
            let to = if let Some(ref ask_id) = inv.fulfills_ask_id {
                crew.ask_waits
                    .get(ask_id)
                    .map(|w| vec![w.asker_member.clone()])
                    .unwrap_or_else(|| vec!["user".to_string()])
            } else {
                vec!["user".to_string()]
            };
            let msg_seq = crew.alloc_seq();
            let msg_id = format!("msg-{msg_seq}");
            crew.messages.push(CrewMessage {
                id: msg_id.clone(),
                seq: msg_seq,
                author: member.to_string(),
                to,
                reply_to: Some(inv.trigger_message.clone()),
                kind: msg_kind,
                body: format!("({}: {reason})", inv_status.as_str()),
                artifacts: inv.artifacts.clone(),
                invocation: Some(inv_id.to_string()),
                chain_id: inv.chain_id.clone(),
                created_at: now,
                metrics: Some(CrewMessageMetrics {
                    status: inv_status.as_str().to_string(),
                    elapsed_secs: elapsed,
                    tokens: None,
                    cost_usd: None,
                    attempt_nonce: inv.attempt_nonce.clone(),
                }),
            });
            if let Some(inv_mut) = crew.invocation_mut(inv_id) {
                inv_mut.result_message = Some(msg_id.clone());
            }
            if let Some(ref ask_id) = inv.fulfills_ask_id {
                let wait_st = match inv_status {
                    InvocationStatus::Stopped => AskWaitStatus::Stopped,
                    InvocationStatus::Cancelled => AskWaitStatus::Cancelled,
                    _ => AskWaitStatus::Failed,
                };
                resolve_ask_wait_and_check_barrier(
                    st,
                    ask_id,
                    wait_st,
                    Some(msg_id),
                    Some(format!("@{member} {}: {reason}", inv_status.as_str())),
                    inv.artifacts.clone(),
                    now,
                );
            }
            if let Some(crew) = st.crew.as_mut() {
                crew.refresh_chain_status(&inv.chain_id, now);
                crew.bump_version();
            }
        });
    }

    fn finalize_invocation_outcome(
        &self,
        member: &str,
        inv_id: &str,
        outcome: crate::runner::core::TurnOutcome,
    ) {
        let now = outcome.ended_at;
        let run_dir = self.tracked.out_dir.clone();

        // Read output.md (always written on disk) and changes.diff (if generated).
        let output_md_path = outcome.attempt_dir.join("output.md");
        let output_md_bytes = if !outcome.nonce.is_empty() {
            match std::fs::read(&output_md_path) {
                Ok(b) => Some(b),
                Err(_) => {
                    let _ = std::fs::write(&output_md_path, outcome.reply.as_bytes());
                    Some(outcome.reply.as_bytes().to_vec())
                }
            }
        } else {
            None
        };
        let diff_bytes = outcome
            .crew_diff
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .filter(|b| !b.is_empty());

        let (summary_text, truncated) =
            truncate_chat_summary(&outcome.reply, CHAT_SUMMARY_MAX_CHARS);

        self.emitter.mutate_control(|st| {
            if let Some(node) = st.nodes.get_mut(member) {
                node.status = outcome.status;
                node.finished_at = Some(now);
            }
            let Some(crew) = st.crew.as_mut() else {
                return;
            };
            let Some(inv_before) = crew.invocation(inv_id).cloned() else {
                return;
            };
            let nonce = if !outcome.nonce.is_empty() {
                outcome.nonce.clone()
            } else {
                inv_before.attempt_nonce.clone().unwrap_or_default()
            };

            // Register output.md (always on disk & in inv.artifacts).
            let output_art_id = output_md_bytes.as_ref().map(|bytes| {
                let seq = crew.alloc_seq();
                let id = format!("art-{seq}");
                let rel = output_md_path
                    .strip_prefix(&run_dir)
                    .unwrap_or(&output_md_path)
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                let rec = build_artifact_record(
                    id.clone(),
                    "output.md".to_string(),
                    rel,
                    "output",
                    bytes,
                    member,
                    inv_id,
                    &nonce,
                    Some("Full invocation output".to_string()),
                    now,
                );
                crew.artifacts.insert(id.clone(), rec);
                id
            });

            // Register changes.diff if non-empty.
            let diff_art_id =
                diff_bytes
                    .as_ref()
                    .zip(outcome.crew_diff.as_ref())
                    .map(|(bytes, diff_path)| {
                        let seq = crew.alloc_seq();
                        let id = format!("art-{seq}");
                        let rel = diff_path
                            .strip_prefix(&run_dir)
                            .unwrap_or(diff_path)
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("/");
                        let rec = build_artifact_record(
                            id.clone(),
                            "changes.diff".to_string(),
                            rel,
                            "diff",
                            bytes,
                            member,
                            inv_id,
                            &nonce,
                            Some("Workspace Git diff captured during invocation".to_string()),
                            now,
                        );
                        crew.artifacts.insert(id.clone(), rec);
                        id
                    });

            // Attach output.md and changes.diff onto invocation.artifacts.
            let all_inv_artifacts = if let Some(inv_mut) = crew.invocation_mut(inv_id) {
                if !nonce.is_empty() {
                    inv_mut.attempt_nonce = Some(nonce.clone());
                }
                if let Some(ref oid) = output_art_id {
                    if !inv_mut.artifacts.contains(oid) {
                        inv_mut.artifacts.push(oid.clone());
                    }
                }
                if let Some(ref did) = diff_art_id {
                    if !inv_mut.artifacts.contains(did) {
                        inv_mut.artifacts.push(did.clone());
                    }
                }
                inv_mut.tokens = outcome.usage.tokens.clone();
                inv_mut.cost_usd = outcome.usage.cost_usd;
                inv_mut.ended_at = Some(now);
                inv_mut.artifacts.clone()
            } else {
                Vec::new()
            };

            let elapsed = outcome
                .started_at
                .or(inv_before.started_at)
                .map(|s| now.saturating_sub(s))
                .unwrap_or(0);

            // Check whether this invocation sent outgoing ask or handoff messages.
            let outgoing_ask_msgs: Vec<String> = crew
                .messages
                .iter()
                .filter(|m| {
                    m.invocation.as_deref() == Some(inv_id) && m.kind == CrewMessageKind::Ask
                })
                .map(|m| m.id.clone())
                .collect();
            let outgoing_handoff_msgs: Vec<String> = crew
                .messages
                .iter()
                .filter(|m| {
                    m.invocation.as_deref() == Some(inv_id) && m.kind == CrewMessageKind::Handoff
                })
                .map(|m| m.id.clone())
                .collect();
            let has_open_asks = crew
                .ask_waits
                .values()
                .any(|w| w.asker_invocation == inv_id && w.status == AskWaitStatus::Waiting);

            let inv_final_status = match outcome.status {
                TaskStatus::Done if has_open_asks => InvocationStatus::WaitingReply,
                TaskStatus::Done => InvocationStatus::Done,
                TaskStatus::Stopped => InvocationStatus::Stopped,
                _ => InvocationStatus::Failed,
            };

            // Attach diff (and output.md only when truncated per Decision #5) onto
            // any outgoing ask/handoff messages, and record metrics.
            let metrics = CrewMessageMetrics {
                status: inv_final_status.as_str().to_string(),
                elapsed_secs: elapsed,
                tokens: outcome.usage.tokens.clone(),
                cost_usd: outcome.usage.cost_usd,
                attempt_nonce: (!nonce.is_empty()).then_some(nonce.clone()),
            };

            if !outgoing_ask_msgs.is_empty() || !outgoing_handoff_msgs.is_empty() {
                for mid in outgoing_ask_msgs.iter().chain(&outgoing_handoff_msgs) {
                    if let Some(m) = crew.message_mut(mid) {
                        if let Some(ref did) = diff_art_id {
                            if !m.artifacts.contains(did) {
                                m.artifacts.push(did.clone());
                            }
                        }
                        if truncated {
                            if let Some(ref oid) = output_art_id {
                                if !m.artifacts.contains(oid) {
                                    m.artifacts.push(oid.clone());
                                }
                            }
                        }
                        if m.metrics.is_none() {
                            m.metrics = Some(metrics.clone());
                        }
                    }
                }
                if let Some(inv_mut) = crew.invocation_mut(inv_id) {
                    inv_mut.status = inv_final_status;
                    if inv_final_status == InvocationStatus::Failed {
                        inv_mut.error = first_non_empty_line(&outcome.stderr);
                    }
                }
                // If an invocation sent --ask, its waits might already have
                // resolved if they were stopped/removed concurrently — check barrier!
                if !outgoing_ask_msgs.is_empty() && !has_open_asks {
                    try_fire_ask_barrier(st, inv_id, now);
                }
            } else {
                // Normal completion (no outgoing ask/handoff).
                let mut chat_artifacts: Vec<String> = inv_before
                    .artifacts
                    .iter()
                    .filter(|id| Some(*id) != output_art_id.as_ref())
                    .cloned()
                    .collect();
                if let Some(ref did) = diff_art_id {
                    if !chat_artifacts.contains(did) {
                        chat_artifacts.push(did.clone());
                    }
                }
                // Decision #5: attach output.md chip to Team Chat message ONLY
                // when the brief summary was truncated (> ~1500 chars).
                if truncated {
                    if let Some(ref oid) = output_art_id {
                        if !chat_artifacts.contains(oid) {
                            chat_artifacts.push(oid.clone());
                        }
                    }
                }

                let reply_msg_id = if let Some(ref explicit_id) = inv_before.explicit_reply_message
                {
                    if let Some(m) = crew.message_mut(explicit_id) {
                        for aid in &chat_artifacts {
                            if !m.artifacts.contains(aid) {
                                m.artifacts.push(aid.clone());
                            }
                        }
                        m.metrics = Some(metrics);
                    }
                    explicit_id.clone()
                } else {
                    let body = match inv_final_status {
                        InvocationStatus::Done => {
                            if summary_text.is_empty() {
                                "(completed with no text output)".to_string()
                            } else {
                                summary_text.clone()
                            }
                        }
                        InvocationStatus::Stopped => {
                            let detail = first_non_empty_line(&outcome.stderr)
                                .unwrap_or_else(|| "stopped".to_string());
                            format!("(stopped: {detail})")
                        }
                        _ => {
                            let detail = first_non_empty_line(&outcome.stderr)
                                .unwrap_or_else(|| "execution failed".to_string());
                            format!("(failed: {detail})")
                        }
                    };
                    let msg_kind = if inv_before.fulfills_ask_id.is_some() {
                        CrewMessageKind::Reply
                    } else {
                        CrewMessageKind::Result
                    };
                    let to = if let Some(ref ask_id) = inv_before.fulfills_ask_id {
                        crew.ask_waits
                            .get(ask_id)
                            .map(|w| vec![w.asker_member.clone()])
                            .unwrap_or_else(|| vec!["user".to_string()])
                    } else {
                        vec!["user".to_string()]
                    };
                    let msg_seq = crew.alloc_seq();
                    let msg_id = format!("msg-{msg_seq}");
                    crew.messages.push(CrewMessage {
                        id: msg_id.clone(),
                        seq: msg_seq,
                        author: member.to_string(),
                        to,
                        reply_to: Some(inv_before.trigger_message.clone()),
                        kind: msg_kind,
                        body,
                        artifacts: chat_artifacts,
                        invocation: Some(inv_id.to_string()),
                        chain_id: inv_before.chain_id.clone(),
                        created_at: now,
                        metrics: Some(metrics),
                    });
                    msg_id
                };

                let reply_body = crew
                    .message(&reply_msg_id)
                    .map(|m| m.body.clone())
                    .unwrap_or_else(|| summary_text.clone());

                if let Some(inv_mut) = crew.invocation_mut(inv_id) {
                    inv_mut.status = inv_final_status;
                    inv_mut.result_message = Some(reply_msg_id.clone());
                    if inv_final_status == InvocationStatus::Failed {
                        inv_mut.error = first_non_empty_line(&outcome.stderr);
                    }
                }

                // Resolve AskWait if this invocation was answering someone's ask.
                if let Some(ref ask_id) = inv_before.fulfills_ask_id {
                    let wait_st = match inv_final_status {
                        InvocationStatus::Done => AskWaitStatus::Answered,
                        InvocationStatus::Stopped => AskWaitStatus::Stopped,
                        InvocationStatus::Cancelled => AskWaitStatus::Cancelled,
                        _ => AskWaitStatus::Failed,
                    };
                    resolve_ask_wait_and_check_barrier(
                        st,
                        ask_id,
                        wait_st,
                        Some(reply_msg_id),
                        Some(reply_body),
                        all_inv_artifacts,
                        now,
                    );
                }
            }

            if let Some(crew) = st.crew.as_mut() {
                crew.refresh_chain_status(&inv_before.chain_id, now);
                crew.bump_version();
            }
        });
    }
}

/// Resolve one `AskWait` and, if all waits belonging to its `asker_invocation`
/// are now settled, trigger the single combined `AskResume` barrier.
fn resolve_ask_wait_and_check_barrier(
    st: &mut RunState,
    ask_id: &str,
    status: AskWaitStatus,
    reply_message_id: Option<String>,
    reply_summary: Option<String>,
    reply_artifacts: Vec<String>,
    now: u64,
) {
    let asker_inv_id = {
        let Some(crew) = st.crew.as_mut() else {
            return;
        };
        let Some(wait) = crew.ask_waits.get_mut(ask_id) else {
            return;
        };
        if wait.status != AskWaitStatus::Waiting {
            return;
        }
        wait.status = status;
        wait.reply_message_id = reply_message_id;
        wait.reply_summary = reply_summary;
        wait.reply_artifacts = reply_artifacts;
        wait.resolved_at = Some(now);
        wait.asker_invocation.clone()
    };
    try_fire_ask_barrier(st, &asker_inv_id, now);
}

/// If `asker_inv_id` is in `WaitingReply` and every one of its `AskWait`s is
/// settled, enqueue ONE combined `AskResume` invocation at the head of the
/// asker's queue (consuming the reserved hop slot).
fn try_fire_ask_barrier(st: &mut RunState, asker_inv_id: &str, now: u64) {
    let Some(crew) = st.crew.as_mut() else {
        return;
    };
    let Some(asker_inv) = crew.invocation(asker_inv_id).cloned() else {
        return;
    };
    if asker_inv.status != InvocationStatus::WaitingReply {
        return;
    }
    let waits: Vec<AskWait> = crew
        .ask_waits
        .values()
        .filter(|w| w.asker_invocation == asker_inv_id)
        .cloned()
        .collect();
    if waits.is_empty() || waits.iter().any(|w| w.status == AskWaitStatus::Waiting) {
        return;
    }

    // Release reserved slot and mark asker_inv done.
    let was_reserved = asker_inv.reserved_ask_resume;
    if let Some(inv_mut) = crew.invocation_mut(asker_inv_id) {
        inv_mut.status = InvocationStatus::Done;
        inv_mut.reserved_ask_resume = false;
    }
    if was_reserved {
        if let Some(ch) = crew.chains.get_mut(&asker_inv.chain_id) {
            ch.reserved_ask_resumes = ch.reserved_ask_resumes.saturating_sub(1);
        }
    }

    // If the chain was stopped or the asker member was removed, do not resume.
    let chain_stopped = crew
        .chains
        .get(&asker_inv.chain_id)
        .is_some_and(|c| c.status == ChainStatus::Stopped);
    let Some(asker_node) = st.nodes.get(&asker_inv.member) else {
        crew.refresh_chain_status(&asker_inv.chain_id, now);
        return;
    };
    if chain_stopped {
        crew.refresh_chain_status(&asker_inv.chain_id, now);
        return;
    }

    // Consume 1 autonomous hop (already covered by the released reserve!).
    if let Some(ch) = crew.chains.get_mut(&asker_inv.chain_id) {
        ch.autonomous_hops_used = ch.autonomous_hops_used.saturating_add(1);
        ch.updated_at = Some(now);
    }

    let mut combined_artifacts = Vec::new();
    let mut wait_ids = Vec::with_capacity(waits.len());
    let mut last_reply_msg = asker_inv.trigger_message.clone();
    for w in &waits {
        wait_ids.push(w.id.clone());
        if let Some(ref mid) = w.reply_message_id {
            last_reply_msg = mid.clone();
        }
        for aid in &w.reply_artifacts {
            if !combined_artifacts.contains(aid) {
                combined_artifacts.push(aid.clone());
            }
        }
    }

    let paused = crew.auto_paused;
    let resume_seq = crew.alloc_seq();
    let resume_id = format!("inv-{resume_seq}");
    let resume_inv = CrewInvocation {
        id: resume_id.clone(),
        seq: resume_seq,
        member: asker_inv.member.clone(),
        attempt_nonce: None,
        trigger: InvocationTrigger::AskResume,
        trigger_message: last_reply_msg,
        initiated_by: waits
            .first()
            .map(|w| w.target_member.clone())
            .unwrap_or_else(|| "system".to_string()),
        parent_invocation: Some(asker_inv.id.clone()),
        fulfills_ask_id: asker_inv.fulfills_ask_id.clone(),
        chain_id: asker_inv.chain_id.clone(),
        hop_index: asker_inv.hop_index.saturating_add(1),
        ask_depth: asker_inv.ask_depth,
        fresh_session: false,
        paused_by_gate: paused,
        status: InvocationStatus::Queued,
        harness: asker_node.harness.clone(),
        model: asker_node.model.clone(),
        input_artifacts: combined_artifacts,
        artifacts: Vec::new(),
        result_message: None,
        error: None,
        queued_at: now,
        started_at: None,
        ended_at: None,
        tokens: None,
        cost_usd: None,
        wait_for_parent_finish: false,
        explicit_reply_message: None,
        ask_resume_waits: wait_ids,
        reserved_ask_resume: false,
        team_updates: None,
    };

    // Decision #2: AskResume has priority over other waiting messages for this member.
    crew.queues
        .entry(asker_inv.member.clone())
        .or_default()
        .insert(0, resume_id);
    crew.invocations.push(resume_inv);
}

/// Handle both sides of `AskWait` + queued invocations when Crew member(s) are
/// removed via `POST /api/runs/:id/patch` (§4.2.2).
pub fn handle_members_removed(tracked: &TrackedRun, st: &mut RunState, removed: &[String]) {
    let now = now_secs();
    // Graph patches refuse to remove a working node, but the status check and
    // this commit are not one transaction: a member claimed in between must
    // still see a stop flag, or its worker would run on for a removed member.
    for member in removed {
        tracked.stop_node(member);
    }
    let removed_set: HashSet<&str> = removed.iter().map(String::as_str).collect();
    let mut chains_to_refresh: HashSet<String> = HashSet::new();
    let mut asks_from_removed_targets: Vec<(String, String)> = Vec::new();

    if let Some(crew) = st.crew.as_mut() {
        for member in removed {
            // Cancel queued invocations belonging to the removed member.
            if let Some(q) = crew.queues.remove(member) {
                for inv_id in q {
                    if let Some(inv) = crew.invocation_mut(&inv_id) {
                        if !inv.status.is_terminal() {
                            inv.status = InvocationStatus::Cancelled;
                            inv.ended_at = Some(now);
                            inv.error = Some("member removed from crew".to_string());
                            chains_to_refresh.insert(inv.chain_id.clone());
                            if let Some(ref aid) = inv.fulfills_ask_id {
                                asks_from_removed_targets.push((aid.clone(), member.clone()));
                            }
                        }
                    }
                }
            }
            // Side (a): removed member was the asker in WaitingReply.
            let waiting_reply_invs: Vec<(String, String, bool)> = crew
                .invocations
                .iter()
                .filter(|i| i.member == *member && i.status == InvocationStatus::WaitingReply)
                .map(|i| (i.id.clone(), i.chain_id.clone(), i.reserved_ask_resume))
                .collect();
            for (inv_id, chain_id, was_reserved) in waiting_reply_invs {
                if let Some(inv) = crew.invocation_mut(&inv_id) {
                    inv.status = InvocationStatus::Cancelled;
                    inv.reserved_ask_resume = false;
                    inv.ended_at = Some(now);
                    inv.error = Some("member removed from crew".to_string());
                }
                if was_reserved {
                    if let Some(ch) = crew.chains.get_mut(&chain_id) {
                        ch.reserved_ask_resumes = ch.reserved_ask_resumes.saturating_sub(1);
                    }
                }
                chains_to_refresh.insert(chain_id);
            }
            for w in crew.ask_waits.values_mut() {
                if w.asker_member == *member && w.status == AskWaitStatus::Waiting {
                    w.status = AskWaitStatus::Cancelled;
                    w.resolved_at = Some(now);
                    chains_to_refresh.insert(w.chain_id.clone());
                }
            }
            // Side (b): removed member was the target of open AskWaits.
            for w in crew.ask_waits.values() {
                if w.target_member == *member
                    && w.status == AskWaitStatus::Waiting
                    && !removed_set.contains(w.asker_member.as_str())
                {
                    asks_from_removed_targets.push((w.id.clone(), member.clone()));
                    chains_to_refresh.insert(w.chain_id.clone());
                }
            }
        }
    }

    // Resolve side (b) waits and trigger barriers for surviving askers.
    for (ask_id, removed_member) in asks_from_removed_targets {
        resolve_ask_wait_and_check_barrier(
            st,
            &ask_id,
            AskWaitStatus::Cancelled,
            None,
            Some(format!("@{removed_member} was removed from the crew")),
            Vec::new(),
            now,
        );
    }
    if let Some(crew) = st.crew.as_mut() {
        for cid in chains_to_refresh {
            crew.refresh_chain_status(&cid, now);
        }
    }
}

/// Settle Crew state on graceful shutdown (`settle_shutdown`, §6.6).
pub fn settle_crew_shutdown(emitter: &Emitter, now: u64) {
    emitter.mutate_control_if_changed(|st| {
        if st.kind != crate::state::RunKind::Crew {
            return false;
        }
        let mut changed = false;
        for n in st.nodes.values_mut() {
            if n.status.is_active() {
                n.status = TaskStatus::Stopped;
                n.ask = None;
                for q in &mut n.questions {
                    q.closed = true;
                }
                n.finished_at = Some(now);
                for a in n.attempts.iter_mut().filter(|a| a.ended_at.is_none()) {
                    a.ended_at = Some(now);
                    a.status = Some(TaskStatus::Stopped.label().to_string());
                }
                changed = true;
            }
        }
        let Some(crew) = st.crew.as_mut() else {
            return changed;
        };
        // Decision #1 applies to the state the operator will see after the
        // restart, so graceful shutdown must not let an in-flight chain turn
        // into an apparently finished/unpaused crew merely because its child
        // process was killed before persistence. Mark the crew paused while
        // the chain/queue is still observably unfinished here; recovery adds
        // the explanatory Team Chat message on the next load.
        let unfinished_at_shutdown = crew
            .chains
            .values()
            .any(|c| c.status == ChainStatus::Active)
            || crew.queues.values().any(|q| !q.is_empty())
            || crew.invocations.iter().any(|i| {
                matches!(
                    i.status,
                    InvocationStatus::Queued
                        | InvocationStatus::Running
                        | InvocationStatus::WaitingOperator
                        | InvocationStatus::WaitingReply
                )
            });
        if unfinished_at_shutdown && !crew.auto_paused {
            crew.auto_paused = true;
            changed = true;
        }
        let mut interrupted_invs: HashSet<String> = HashSet::new();
        for inv in &mut crew.invocations {
            if inv.status.is_running() {
                inv.status = InvocationStatus::Stopped;
                inv.ended_at = Some(now);
                inv.error = Some("interrupted by zori shutdown".to_string());
                interrupted_invs.insert(inv.id.clone());
                changed = true;
            }
        }
        for w in crew.ask_waits.values_mut() {
            if w.status == AskWaitStatus::Waiting && interrupted_invs.contains(&w.target_invocation)
            {
                w.status = AskWaitStatus::Stopped;
                w.resolved_at = Some(now);
                w.reply_summary =
                    Some(format!("@{} interrupted by zori shutdown", w.target_member));
                changed = true;
            }
        }
        if changed {
            crew.bump_version();
        }
        changed
    });
}

/// Recover a Crew run loaded from disk after restart (`load_run`, §6.6 & Decision #1).
/// Returns true if the snapshot was modified and should be persisted immediately.
pub fn recover_crew_on_load(snap: &mut RunState, flow: &crate::config::Flow, now: u64) -> bool {
    let mut changed = false;
    let tasks_by_id: HashMap<&str, &crate::config::Task> =
        flow.tasks.iter().map(|t| (t.id.as_str(), t)).collect();

    // Ensure node role & resumable flags are populated from the loaded flow.
    for (id, n) in &mut snap.nodes {
        if let Some(t) = tasks_by_id.get(id.as_str()) {
            if n.role != t.role {
                n.role = t.role.clone();
                changed = true;
            }
            if n.resumable.is_none() {
                n.resumable = Some(
                    crate::runner::connector_for(flow, t)
                        .map(|c| is_connector_resumable(&c))
                        .unwrap_or(true),
                );
                changed = true;
            }
        }
        // Active members from a sudden crash become Stopped (NOT Stale!),
        // keeping their session, history, and attempts intact.
        if !n.status.is_terminal() && n.status != TaskStatus::Pending {
            n.status = TaskStatus::Stopped;
            n.ask = None;
            n.finished_at = Some(now);
            for a in n.attempts.iter_mut().filter(|a| a.ended_at.is_none()) {
                a.ended_at = Some(now);
                a.status = Some(TaskStatus::Stopped.label().to_string());
            }
            for q in &mut n.questions {
                q.closed = true;
            }
            changed = true;
        }
    }

    let crew = snap
        .crew
        .get_or_insert_with(|| CrewState::from_config(ResolvedCrewConfig::from_flow(flow), false));

    let mut interrupted_invs: HashSet<String> = HashSet::new();
    for inv in &mut crew.invocations {
        if inv.status.is_running() {
            inv.status = InvocationStatus::Stopped;
            inv.ended_at = Some(now);
            inv.error = Some("interrupted by zori restart".to_string());
            interrupted_invs.insert(inv.id.clone());
            changed = true;
        }
    }

    let mut waits_to_resolve: Vec<(String, String)> = Vec::new();
    for w in crew.ask_waits.values() {
        if w.status == AskWaitStatus::Waiting && interrupted_invs.contains(&w.target_invocation) {
            waits_to_resolve.push((w.id.clone(), w.target_member.clone()));
        }
    }
    let interrupted_by_graceful_shutdown = crew
        .invocations
        .iter()
        .any(|i| i.error.as_deref() == Some("interrupted by zori shutdown"));
    // A historical shutdown error must not pause every future restart by
    // itself: once the operator has resumed and the work is otherwise settled,
    // loading the standing crew is clean again. It only explains the pause
    // already persisted by settle_crew_shutdown (and the first recovery below).
    let has_unresolved = !interrupted_invs.is_empty()
        || !waits_to_resolve.is_empty()
        || crew.queues.values().any(|q| !q.is_empty())
        || crew
            .chains
            .values()
            .any(|c| c.status == ChainStatus::Active)
        || crew.invocations.iter().any(|i| {
            matches!(
                i.status,
                InvocationStatus::Queued | InvocationStatus::WaitingReply
            )
        });

    // Decision #1: auto-pause BEFORE firing any ask-resume barrier so nothing
    // starts burning tokens immediately after restart!
    if has_unresolved {
        if !crew.auto_paused {
            crew.auto_paused = true;
            changed = true;
        }
        for inv in &mut crew.invocations {
            if inv.status == InvocationStatus::Queued && inv.trigger != InvocationTrigger::User {
                inv.paused_by_gate = true;
            }
        }
    }

    for (ask_id, target_member) in waits_to_resolve {
        resolve_ask_wait_and_check_barrier(
            snap,
            &ask_id,
            AskWaitStatus::Stopped,
            None,
            Some(format!("@{target_member} interrupted by zori restart")),
            Vec::new(),
            now,
        );
        changed = true;
    }

    let needs_shutdown_notice =
        interrupted_by_graceful_shutdown && snap.crew.as_ref().is_some_and(|c| c.auto_paused);
    if has_unresolved || needs_shutdown_notice {
        if let Some(crew) = snap.crew.as_mut() {
            const RESTART_NOTICE: &str = "Zori перезапущен. Прерванные запуски остановлены; автокоммуникация поставлена на паузу — нажмите Resume или отправьте новое сообщение.";
            // Dedup against the tail only: a crash after the operator resumed
            // and chatted must still earn a fresh notice.
            let already_noticed = crew
                .messages
                .last()
                .is_some_and(|m| m.kind == CrewMessageKind::System && m.body == RESTART_NOTICE);
            if !already_noticed {
                let chain_id = crew
                    .chains
                    .values()
                    .rev()
                    .find(|c| c.status == ChainStatus::Active)
                    .map(|c| c.id.clone())
                    .unwrap_or_else(|| "system".to_string());
                let seq = crew.alloc_seq();
                crew.messages.push(CrewMessage {
                    id: format!("msg-{seq}"),
                    seq,
                    author: "system".to_string(),
                    to: Vec::new(),
                    reply_to: None,
                    kind: CrewMessageKind::System,
                    body: RESTART_NOTICE.to_string(),
                    artifacts: Vec::new(),
                    invocation: None,
                    chain_id,
                    created_at: now,
                    metrics: None,
                });
                crew.bump_version();
                changed = true;
            }
        }
    }

    snap.recompute_status();
    changed
}

fn published_name_candidates(name: &str) -> impl Iterator<Item = String> + use<'_> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    (2..=9999)
        .map(move |i| match ext {
            Some(e) => format!("{stem}-{i}.{e}"),
            None => format!("{stem}-{i}"),
        })
        .chain(std::iter::once(format!("{name}-{}", now_secs())))
}

/// Publish `tmp` under `name`, falling back to `name-2`, `name-3`, … when
/// that name is taken. Reservation is `link(2)`, which fails with
/// `AlreadyExists` atomically: two publishes racing for the same name can
/// never overwrite each other the way check-then-`rename(2)` would.
fn commit_published(
    dir: &std::path::Path,
    name: &str,
    tmp: &std::path::Path,
) -> std::io::Result<String> {
    let mut candidates = std::iter::once(name.to_string()).chain(published_name_candidates(name));
    loop {
        let candidate = candidates.next().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "published name exhausted",
            )
        })?;
        let dest = dir.join(&candidate);
        match std::fs::hard_link(tmp, &dest) {
            Ok(()) => {
                let _ = std::fs::remove_file(tmp);
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

fn first_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| {
            if l.chars().count() <= 240 {
                l.to_string()
            } else {
                let s: String = l.chars().take(239).collect();
                format!("{s}…")
            }
        })
}

fn append_operator_answer(prompt: String, answer: Option<String>) -> String {
    let Some(answer) = answer else {
        return prompt;
    };
    format!(
        "{prompt}

# Operator answer
The operator answered your question:

{answer}

Continue the current crew request using this answer."
    )
}

fn looks_like_session_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("session not found")
        || lower.contains("unknown session")
        || lower.contains("invalid session")
        || lower.contains("thread not found")
        || lower.contains("expired session")
        || lower.contains("cannot resume")
}

#[cfg(test)]
mod guard_tests {
    #[test]
    fn commit_published_never_overwrites_an_existing_name() {
        let dir = std::env::temp_dir().join(format!(
            "zori-crew-publish-{}-{}",
            std::process::id(),
            crate::artifacts::new_run_id("publish")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let tmp = |body: &str| {
            let path = dir.join(format!(".{}.tmp", body));
            std::fs::write(&path, body).unwrap();
            path
        };

        std::fs::write(dir.join("notes.md"), "first").unwrap();
        let second = tmp("second");
        assert_eq!(
            commit_published(&dir, "notes.md", &second).unwrap(),
            "notes-2.md"
        );
        assert!(!second.exists(), "the staging file is consumed on success");
        std::fs::write(dir.join("notes-2.md"), "taken meanwhile").unwrap();
        let third = tmp("third");
        assert_eq!(
            commit_published(&dir, "notes.md", &third).unwrap(),
            "notes-3.md"
        );

        // Staging names are unique per call, so two publishes in one process
        // never share a staging file either.
        let (a, b) = (tmp("fourth"), tmp("fifth"));
        assert_ne!(a, b);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    #[test]
    fn member_slot_is_released_when_a_worker_unwinds() {
        let dir = std::env::temp_dir().join(format!(
            "zori-crew-guard-{}-{}",
            std::process::id(),
            crate::artifacts::new_run_id("guard")
        ));
        let flow = crate::config::Flow {
            orchestration: None,
            skills: vec![],
            skills_dirs: vec![],
            team_context: None,
            watchdog: None,
            name: "guard".into(),
            mode: crate::config::FlowMode::Pipeline,
            crew: None,
            cwd: None,
            default_timeout_secs: None,
            max_parallel: None,
            permission_mode: None,
            inputs: Default::default(),
            harnesses: Default::default(),
            tasks: vec![],
        };
        let (_emitter, _tracked, coord) = super::super::tests::build_crew_runtime(flow, &dir);
        let is_in_flight = |m: &str| {
            coord
                .in_flight_members
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .contains(m)
        };

        coord
            .in_flight_members
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert("alice".into());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = MemberGuard {
                coord: coord.clone(),
                member: "alice".into(),
                armed: true,
            };
            panic!("boom");
        }));
        assert!(unwound.is_err(), "the worker body must have panicked");
        assert!(
            !is_in_flight("alice"),
            "a panicking worker must not leave its member wedged in `in_flight_members`"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
