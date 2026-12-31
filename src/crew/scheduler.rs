//! Crew scheduler (`CrewCoordinator`): FIFO per-member queues, bounded
//! `max_parallel` concurrency, per-`cwd` `RwLock` with `read_only`, structured
//! `ask`/`handoff`/`reply` routing, fan-out barriers with reserved hop budget,
//! cycle detection, pause/resume, stop invocation/chain, and restart recovery.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};

use futures_util::FutureExt;

use crate::config::{CrewWorkspaceMode, ResolvedCrewConfig, Workspace};
use crate::control::{AgentClaims, AgentScope};
use crate::crew::context::{
    build_artifact_record, is_connector_resumable, is_member_read_only, render_fresh_prompt,
    render_resume_prompt, truncate_chat_summary, CHAT_SUMMARY_MAX_CHARS,
};
use crate::crew::model::{
    AskWait, AskWaitStatus, ChainStatus, CrewArtifact, CrewChain, CrewInvocation, CrewMessage,
    CrewMessageKind, CrewMessageMetrics, CrewState, IntegrationBlocker, IntegrationRecord,
    IntegrationStatus, InvocationStatus, InvocationTrigger,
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

/// Optional harness/model override for
/// [`CrewCoordinator::retry_invocation`]. Absent fields keep the member's
/// current pair; `model: Some(None)` clears the model.
#[derive(Debug, Clone, Default)]
pub struct CrewRetryPair {
    pub harness: Option<String>,
    pub model: Option<Option<String>>,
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

#[derive(Debug)]
struct NotAGitRepository {
    cwd: PathBuf,
}

impl std::fmt::Display for NotAGitRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "crew workspace mode 'worktree' requires the flow cwd {} to be inside a git repository",
            self.cwd.display()
        )
    }
}

impl std::error::Error for NotAGitRepository {}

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
    /// Serializes all Git trunk mutations (prepare sync, integration, land).
    integration_lock: Arc<tokio::sync::Mutex<()>>,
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
            integration_lock: Arc::new(tokio::sync::Mutex::new(())),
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
                if crew.integration_blockers.contains_key(member)
                    && !matches!(
                        inv.trigger,
                        InvocationTrigger::IntegrationFix | InvocationTrigger::User
                    )
                {
                    continue;
                }
                if crew.has_waiting_reply(member)
                    && !matches!(
                        inv.trigger,
                        InvocationTrigger::AskResume | InvocationTrigger::IntegrationFix
                    )
                {
                    continue;
                }
                if crew.auto_paused
                    && inv.trigger != InvocationTrigger::User
                    && !inv.operator_forced
                {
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
                let Some((trigger, was_paused_by_gate, operator_forced)) = crew
                    .invocation(&head_id)
                    .map(|i| (i.trigger, i.paused_by_gate, i.operator_forced))
                else {
                    continue;
                };
                // While a member-side integration merge is open, autonomous
                // traffic waits behind the system-generated fix turn. Explicit
                // user messages remain the operator's recovery escape hatch
                // (for example after resolving the merge out-of-band).
                if crew.integration_blockers.contains_key(&member)
                    && !matches!(
                        trigger,
                        InvocationTrigger::IntegrationFix | InvocationTrigger::User
                    )
                {
                    continue;
                }
                // Decision #2: while member is in WaitingReply, only its own
                // AskResume may run; other queued messages wait behind it.
                if waiting_reply
                    && !matches!(
                        trigger,
                        InvocationTrigger::AskResume | InvocationTrigger::IntegrationFix
                    )
                {
                    continue;
                }
                // Pause gate blocks autonomous invocations (`Ask`/`Handoff`/`AskResume`).
                if crew.auto_paused && trigger != InvocationTrigger::User && !operator_forced {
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
                integration: None,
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
                    operator_forced: false,
                    wait_for_parent_finish: false,
                    explicit_reply_message: None,
                    ask_resume_waits: Vec::new(),
                    reserved_ask_resume: false,
                    team_updates: None,
                    workspace_note: None,
                    integration: None,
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
                    integration: None,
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
                    integration: None,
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
                    integration: None,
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
                            operator_forced: false,
                            wait_for_parent_finish: true,
                            explicit_reply_message: None,
                            ask_resume_waits: Vec::new(),
                            reserved_ask_resume: false,
            team_updates: None,
                    workspace_note: None,
                    integration: None,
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
                    integration: None,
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
                    integration: None,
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
                    integration: None,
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
                            operator_forced: false,
                            wait_for_parent_finish: true,
                            explicit_reply_message: None,
                            ask_resume_waits: Vec::new(),
                            reserved_ask_resume: false,
            team_updates: None,
                    workspace_note: None,
                    integration: None,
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
    fn run_id(&self) -> String {
        self.emitter.read(|st| st.run_id.clone())
    }

    fn require_worktree_crew(
        &self,
    ) -> Result<(crate::config::Flow, ResolvedCrewConfig, PathBuf), CrewError> {
        let flow = self.tracked.effective_flow();
        let config = self.crew_config();
        if config.workspace != CrewWorkspaceMode::Worktree {
            return Err(CrewError::bad(
                "not_worktree_crew",
                "crew is not configured with crew.workspace: worktree",
            ));
        }
        let project_cwd = Self::flow_project_cwd(&flow);
        Ok((flow, config, project_cwd))
    }

    /// Operator-facing trunk summary (`GET /api/runs/:id/crew/trunk`).
    pub async fn crew_trunk_status(&self) -> Result<serde_json::Value, CrewError> {
        let (flow, config, project_cwd) = self.require_worktree_crew()?;
        let member_ids: Vec<String> = flow
            .tasks
            .iter()
            .filter(|task| Self::use_member_worktree(task, &config))
            .map(|task| task.id.clone())
            .collect();
        let blockers = self.emitter.read(|st| {
            st.crew
                .as_ref()
                .map(|crew| crew.integration_blockers.clone())
                .unwrap_or_default()
        });
        let run_dir = self.tracked.out_dir.clone();
        let run_id = self.run_id();
        let integration_mutex = self.integration_lock.clone();
        let _integration_guard = integration_mutex.lock().await;
        let result = tokio::task::spawn_blocking(move || {
            let trunk = crate::crew::workspace::CrewTrunk::ensure(
                &run_dir,
                &project_cwd,
                &run_id,
                config.land_target.as_deref(),
            )?;
            let diffstat = trunk.diffstat_since_base()?;
            let mut members = Vec::new();
            for member in member_ids {
                let divergence = trunk.member_divergence(&member)?;
                members.push(serde_json::json!({
                    "id": member,
                    "branch": trunk.member_branch(&member),
                    "path": trunk.member_path(&member),
                    "exists": divergence.is_some(),
                    "ahead": divergence.map(|(ahead, _)| ahead).unwrap_or(0),
                    "behind": divergence.map(|(_, behind)| behind).unwrap_or(0),
                }));
            }
            Ok::<_, anyhow::Error>((trunk.state.clone(), diffstat, members))
        })
        .await;
        match result {
            Ok(Ok((state, diffstat, members))) => Ok(serde_json::json!({
                "target": state.target,
                "base_commit": state.base_commit,
                "trunk_head": state.trunk_head,
                "upstream_synced_at": state.upstream_synced_at,
                "integrations": state.integrations,
                "lands": state.lands,
                "diffstat": diffstat,
                "members": members,
                "integration_blockers": blockers,
            })),
            Ok(Err(e)) => Err(CrewError::conflict(
                "trunk_unavailable",
                format!("reading crew trunk: {e:#}"),
            )),
            Err(e) => Err(CrewError::Internal(format!(
                "crew trunk status worker failed to join: {e}"
            ))),
        }
    }

    /// Whether the Crew is idle enough for a workspace-mode migration.
    fn crew_is_idle(&self) -> bool {
        self.emitter.read(|st| {
            if st.nodes.values().any(|n| n.status.is_active()) {
                return false;
            }
            let Some(crew) = st.crew.as_ref() else {
                return false;
            };
            !crew.invocations.iter().any(|inv| !inv.status.is_terminal())
                && crew.queues.values().all(Vec::is_empty)
        })
    }

    /// Operator-facing workspace/migration status. Unlike `crew_trunk_status`
    /// this endpoint also works for shared-mode Crews.
    pub async fn crew_workspace_status(&self) -> Result<serde_json::Value, CrewError> {
        let flow = self.tracked.effective_flow();
        let config = self.crew_config();
        let project_cwd = Self::flow_project_cwd(&flow);
        let idle = self.crew_is_idle();
        let blockers = self.emitter.read(|st| {
            st.crew
                .as_ref()
                .map(|crew| crew.integration_blockers.clone())
                .unwrap_or_default()
        });
        let probe = tokio::task::spawn_blocking(move || {
            let root = crate::crew::diff::find_git_root(&project_cwd)?;
            let dirty = match root.as_ref() {
                Some(root) => crate::crew::workspace::status_porcelain_lines(root)?,
                None => Vec::new(),
            };
            Ok::<_, anyhow::Error>((root, dirty))
        })
        .await;
        let (git_root, checkout_dirty) = match probe {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                return Err(CrewError::bad(
                    "workspace_status_unavailable",
                    format!("inspecting crew workspace migration state: {e:#}"),
                ))
            }
            Err(e) => {
                return Err(CrewError::Internal(format!(
                    "crew workspace status worker failed to join: {e}"
                )))
            }
        };
        Ok(serde_json::json!({
            "workspace": config.workspace,
            "idle": idle,
            "git_repo": git_root.is_some(),
            "git_root": git_root,
            "checkout_dirty": checkout_dirty,
            "integration_blockers": blockers,
        }))
    }

    /// Migrate an idle Crew between shared and worktree execution. Mode switches
    /// deliberately start every member fresh: the filesystem meaning of its cwd
    /// changes, so native session resume would otherwise carry stale mental state.
    pub async fn set_crew_workspace(
        &self,
        workspace: crate::config::CrewWorkspaceMode,
        abandon_trunk: bool,
    ) -> Result<serde_json::Value, CrewError> {
        let flow = self.tracked.effective_flow();
        let mut config = self.crew_config();
        if config.workspace == workspace {
            return Ok(serde_json::json!({
                "workspace": workspace,
                "changed": false,
                "warning": null,
            }));
        }
        if !self.crew_is_idle() {
            return Err(CrewError::conflict(
                "crew_not_idle",
                "workspace mode can only be changed while the Crew has no queued, running or waiting invocations",
            ));
        }
        let blocker_members: Vec<String> = self.emitter.read(|st| {
            st.crew
                .as_ref()
                .map(|crew| crew.integration_blockers.keys().cloned().collect())
                .unwrap_or_default()
        });
        if !blocker_members.is_empty() {
            return Err(CrewError::conflict(
                "integration_conflicts_open",
                format!(
                    "resolve or discard open integration conflicts before changing workspace mode: {}",
                    blocker_members.join(", ")
                ),
            ));
        }
        let project_cwd = Self::flow_project_cwd(&flow);
        let mut warning: Option<String> = None;
        let mut unlanded_files = 0usize;

        match (config.workspace, workspace) {
            (
                crate::config::CrewWorkspaceMode::Shared,
                crate::config::CrewWorkspaceMode::Worktree,
            ) => {
                let run_dir = self.tracked.out_dir.clone();
                let run_id = self.run_id();
                let probe_cwd = project_cwd.clone();
                let land_target = config.land_target.clone();
                let prepared = tokio::task::spawn_blocking(move || {
                    let root = crate::crew::diff::find_git_root(&probe_cwd)?.ok_or_else(|| {
                        NotAGitRepository {
                            cwd: probe_cwd.clone(),
                        }
                    })?;
                    let dirty = crate::crew::workspace::status_porcelain_lines(&root)?;
                    crate::crew::workspace::CrewTrunk::ensure(
                        &run_dir,
                        &probe_cwd,
                        &run_id,
                        land_target.as_deref(),
                    )?;
                    Ok::<_, anyhow::Error>(dirty)
                })
                .await;
                let dirty = match prepared {
                    Ok(Ok(dirty)) => dirty,
                    Ok(Err(e)) => {
                        let code = if e.downcast_ref::<NotAGitRepository>().is_some() {
                            "not_a_git_repo"
                        } else {
                            "workspace_migration_failed"
                        };
                        return Err(CrewError::bad(
                            code,
                            format!("initialising Crew worktree trunk: {e:#}"),
                        ));
                    }
                    Err(e) => {
                        return Err(CrewError::Internal(format!(
                            "workspace migration worker failed to join: {e}"
                        )))
                    }
                };
                if !dirty.is_empty() {
                    warning = Some(format!(
                        "the original checkout has {} uncommitted status entr{}; uncommitted files were not copied into the Crew trunk",
                        dirty.len(),
                        if dirty.len() == 1 { "y" } else { "ies" }
                    ));
                }
            }
            (
                crate::config::CrewWorkspaceMode::Worktree,
                crate::config::CrewWorkspaceMode::Shared,
            ) => {
                let run_dir = self.tracked.out_dir.clone();
                let run_id = self.run_id();
                let project_cwd_for_diff = project_cwd.clone();
                let land_target = config.land_target.clone();
                let integration_mutex = self.integration_lock.clone();
                let diff = {
                    let _integration_guard = integration_mutex.lock().await;
                    tokio::task::spawn_blocking(move || {
                        let trunk = crate::crew::workspace::CrewTrunk::ensure(
                            &run_dir,
                            &project_cwd_for_diff,
                            &run_id,
                            land_target.as_deref(),
                        )?;
                        trunk.diffstat_since_base()
                    })
                    .await
                };
                let diffstat = match diff {
                    Ok(Ok(diffstat)) => diffstat,
                    Ok(Err(e)) => {
                        return Err(CrewError::conflict(
                            "trunk_unavailable",
                            format!("reading crew trunk before workspace migration: {e:#}"),
                        ))
                    }
                    Err(e) => {
                        return Err(CrewError::Internal(format!(
                            "workspace migration worker failed to join: {e}"
                        )))
                    }
                };
                unlanded_files = diffstat.len();
                if unlanded_files > 0 && !abandon_trunk {
                    return Err(CrewError::conflict(
                        "unlanded_trunk",
                        format!(
                            "the Crew trunk still has unlanded changes in {unlanded_files} file(s); land the trunk or repeat with abandon_trunk=true"
                        ),
                    ));
                }
                if unlanded_files > 0 {
                    warning = Some(format!(
                        "unlanded Crew trunk changes in {unlanded_files} file(s) remain only in zori branch/archive refs"
                    ));
                }
            }
            // Equality returns before the match; these arms only satisfy exhaustiveness.
            (
                crate::config::CrewWorkspaceMode::Shared,
                crate::config::CrewWorkspaceMode::Shared,
            )
            | (
                crate::config::CrewWorkspaceMode::Worktree,
                crate::config::CrewWorkspaceMode::Worktree,
            ) => {}
        }

        // Durably commit the mode in flow.yml before changing live Crew state.
        // If the write fails, nothing user-visible has migrated yet and the
        // operator can correct the filesystem and retry. On restart the loader
        // reconciles Crew state with this durable value (clearing sessions on a
        // mode change), so the flow-first ordering is the commit point.
        let persist_result = (|| -> Result<(), String> {
            let admission = self.tracked.lock_graph();
            let mut desired_flow = self.tracked.effective_flow();
            desired_flow
                .crew
                .get_or_insert_with(crate::config::CrewConfig::default)
                .workspace = Some(workspace);
            let yaml = crate::husky::snapshot_yaml(&desired_flow)
                .map_err(|e| format!("serialising migrated crew flow: {e}"))?;
            let path = self.tracked.out_dir.join("flow.yml");
            crate::artifacts::write_atomic(&path, yaml.as_bytes())
                .map_err(|e| format!("writing {}: {e}", path.display()))?;
            // Keep the admission lock until the in-memory commit point too:
            // a concurrent graph patch must not persist the pre-migration
            // workspace back over the flow-first write.
            self.tracked.set_crew_workspace_override(workspace);
            drop(admission);
            Ok(())
        })();
        if let Err(e) = persist_result {
            return Err(CrewError::Internal(format!(
                "cannot persist workspace migration: {e}"
            )));
        }

        config.workspace = workspace;
        let now = now_secs();
        let mut fresh_sessions = 0usize;
        self.emitter.mutate_control(|st| {
            for node in st.nodes.values_mut() {
                if node.session.take().is_some() {
                    fresh_sessions += 1;
                }
            }
            let Some(crew) = st.crew.as_mut() else {
                return;
            };
            crew.config.workspace = workspace;
            let chain_id = crew
                .chains
                .values()
                .rev()
                .find(|c| c.status == ChainStatus::Active)
                .map(|c| c.id.clone())
                .unwrap_or_else(|| "system".to_string());
            let body = match workspace {
                crate::config::CrewWorkspaceMode::Worktree => {
                    "Crew workspace mode switched to worktree. Future member turns start fresh in persistent per-member worktrees; uncommitted state in the original checkout is not part of the Crew trunk.".to_string()
                }
                crate::config::CrewWorkspaceMode::Shared => {
                    if unlanded_files > 0 {
                        "Crew workspace mode switched to shared. The unlanded trunk was explicitly abandoned in place; zori branches remain as archive/history. Future member turns start fresh in the shared checkout.".to_string()
                    } else {
                        "Crew workspace mode switched to shared. Future member turns start fresh in the shared checkout.".to_string()
                    }
                }
            };
            let seq = crew.alloc_seq();
            crew.messages.push(CrewMessage {
                id: format!("msg-{seq}"),
                seq,
                author: "system".to_string(),
                to: Vec::new(),
                reply_to: None,
                kind: CrewMessageKind::System,
                body,
                artifacts: Vec::new(),
                invocation: None,
                chain_id,
                created_at: now,
                metrics: None,
                integration: None,
            });
            crew.bump_version();
        });
        Ok(serde_json::json!({
            "workspace": workspace,
            "changed": true,
            "fresh_sessions": fresh_sessions,
            "unlanded_files": unlanded_files,
            "warning": warning,
        }))
    }

    /// Operator action: authorize one more automatic integration-fix turn even
    /// if the automatic attempt budget was exhausted. This does not resume the
    /// rest of autonomous Crew traffic.
    pub fn retry_integration_fix(&self, member: &str) -> Result<serde_json::Value, CrewError> {
        if self.crew_config().workspace != crate::config::CrewWorkspaceMode::Worktree {
            return Err(CrewError::bad(
                "not_worktree_crew",
                "crew is not configured with crew.workspace: worktree",
            ));
        }
        let (parent_inv, record) = self.emitter.read(|st| {
            let Some(crew) = st.crew.as_ref() else {
                return Err(CrewError::bad("not_crew", "run has no Crew state"));
            };
            if !st.nodes.contains_key(member) {
                return Err(CrewError::not_found(
                    "unknown_member",
                    format!("unknown crew member '{member}'"),
                ));
            }
            let Some(blocker) = crew.integration_blockers.get(member).cloned() else {
                return Err(CrewError::not_found(
                    "integration_blocker_not_found",
                    format!("crew member '@{member}' has no open integration conflict/error"),
                ));
            };
            let fix_in_flight = crew.invocations.iter().any(|inv| {
                inv.member == member
                    && inv.trigger == InvocationTrigger::IntegrationFix
                    && matches!(
                        inv.status,
                        InvocationStatus::Queued
                            | InvocationStatus::Running
                            | InvocationStatus::WaitingOperator
                    )
            });
            if fix_in_flight {
                return Err(CrewError::conflict(
                    "integration_fix_in_flight",
                    format!("an integration-fix turn for '@{member}' is already queued or running"),
                ));
            }
            let Some(parent) = crew.invocation(&blocker.since_invocation).cloned() else {
                return Err(CrewError::conflict(
                    "integration_origin_missing",
                    format!("original integration invocation '{}' is missing", blocker.since_invocation),
                ));
            };
            if crew
                .chains
                .get(&parent.chain_id)
                .is_some_and(|chain| chain.status == ChainStatus::Stopped)
            {
                return Err(CrewError::conflict(
                    "chain_stopped",
                    "the chain that caused this integration conflict is stopped; use an explicit user message or discard instead",
                ));
            }
            Ok((
                parent,
                IntegrationRecord {
                    status: blocker.status,
                    from: None,
                    to: None,
                    conflict_files: blocker.conflict_files.clone(),
                    error: blocker.error.clone(),
                },
            ))
        })?;
        self.emitter.mutate_control(|st| {
            if let Some(crew) = st.crew.as_mut() {
                if let Some(blocker) = crew.integration_blockers.get_mut(member) {
                    blocker.fix_attempts = 0;
                    blocker.updated_at = now_secs();
                }
                crew.bump_version();
            }
        });
        self.handle_integration_problem(member, &parent_inv.id, None, &record, true);
        let fix = self.emitter.read(|st| {
            st.crew.as_ref().and_then(|crew| {
                crew.invocations
                    .iter()
                    .rev()
                    .find(|inv| {
                        inv.member == member
                            && inv.trigger == InvocationTrigger::IntegrationFix
                            && inv.parent_invocation.as_deref() == Some(parent_inv.id.as_str())
                            && matches!(
                                inv.status,
                                InvocationStatus::Queued
                                    | InvocationStatus::Running
                                    | InvocationStatus::WaitingOperator
                            )
                    })
                    .cloned()
            })
        });
        Ok(serde_json::json!({
            "member": member,
            "status": if fix.is_some() { "queued" } else { "not-queued" },
            "invocation": fix,
        }))
    }

    /// Atomically reject a discard while its fix is active, otherwise cancel
    /// queued fix attempts before git mutation starts. Keeping both operations
    /// in one control-state mutation closes the discard/scheduler TOCTOU race.
    pub(crate) fn cancel_queued_integration_fixes_for_discard(
        &self,
        member: &str,
    ) -> Result<(), CrewError> {
        let mut outcome = Ok(());
        self.emitter.mutate_control(|st| {
            let Some(crew) = st.crew.as_mut() else {
                outcome = Err(CrewError::bad("not_crew", "run has no Crew state"));
                return;
            };
            let active_fix = crew.invocations.iter().any(|inv| {
                inv.member == member
                    && inv.trigger == InvocationTrigger::IntegrationFix
                    && matches!(
                        inv.status,
                        InvocationStatus::Running | InvocationStatus::WaitingOperator
                    )
            });
            if active_fix {
                outcome = Err(CrewError::conflict(
                    "integration_fix_running",
                    format!("stop the running integration-fix turn for '@{member}' before discarding its work"),
                ));
                return;
            }
            let now = now_secs();
            let mut changed = false;
            for inv in &mut crew.invocations {
                if inv.member == member
                    && inv.trigger == InvocationTrigger::IntegrationFix
                    && inv.status == InvocationStatus::Queued
                {
                    inv.status = InvocationStatus::Cancelled;
                    inv.ended_at = Some(now);
                    inv.error = Some(
                        "cancelled because the operator started discarding the conflicted member state"
                            .to_string(),
                    );
                    changed = true;
                }
            }
            if changed {
                crew.bump_version();
            }
        });
        outcome
    }

    /// Operator action: abandon a member's unintegrated branch state after
    /// archiving its tip in a sibling zori branch, then reset the member to trunk.
    pub async fn discard_integration(&self, member: &str) -> Result<serde_json::Value, CrewError> {
        let (flow, config, project_cwd) = self.require_worktree_crew()?;
        if !flow.tasks.iter().any(|task| task.id == member) {
            return Err(CrewError::not_found(
                "unknown_member",
                format!("unknown crew member '{member}'"),
            ));
        }
        let blocker = self.emitter.read(|st| {
            let Some(crew) = st.crew.as_ref() else {
                return Err(CrewError::bad("not_crew", "run has no Crew state"));
            };
            let active_fix = crew.invocations.iter().any(|inv| {
                inv.member == member
                    && inv.trigger == InvocationTrigger::IntegrationFix
                    && matches!(
                        inv.status,
                        InvocationStatus::Running | InvocationStatus::WaitingOperator
                    )
            });
            if active_fix {
                return Err(CrewError::conflict(
                    "integration_fix_running",
                    format!("stop the running integration-fix turn for '@{member}' before discarding its work"),
                ));
            }
            crew.integration_blockers.get(member).cloned().ok_or_else(|| {
                CrewError::not_found(
                    "integration_blocker_not_found",
                    format!("crew member '@{member}' has no open integration conflict/error"),
                )
            })
        })?;

        self.cancel_queued_integration_fixes_for_discard(member)?;

        let run_dir = self.tracked.out_dir.clone();
        let run_id = self.run_id();
        let member_owned = member.to_string();
        let conflict_files = blocker.conflict_files.clone();
        let integration_mutex = self.integration_lock.clone();
        let result = {
            let _integration_guard = integration_mutex.lock().await;
            tokio::task::spawn_blocking(move || {
                let mut trunk = crate::crew::workspace::CrewTrunk::ensure(
                    &run_dir,
                    &project_cwd,
                    &run_id,
                    config.land_target.as_deref(),
                )?;
                let checkout = crate::crew::workspace::existing_member_checkout(
                    &trunk,
                    &project_cwd,
                    &member_owned,
                )?;
                crate::crew::workspace::discard_member_integration(
                    &mut trunk,
                    &checkout,
                    &format!("operator-discard-{}", now_secs()),
                    conflict_files,
                )
            })
            .await
        };
        let (record, archive_branch) = match result {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => {
                return Err(CrewError::conflict(
                    "discard_failed",
                    format!("discarding member integration state: {e:#}"),
                ))
            }
            Err(e) => {
                return Err(CrewError::Internal(format!(
                    "crew discard worker failed to join: {e}"
                )))
            }
        };

        let now = now_secs();
        self.emitter.mutate_control(|st| {
            let pending_ask = {
                let Some(crew) = st.crew.as_mut() else {
                    return;
                };
                for inv in &mut crew.invocations {
                    if inv.member == member
                        && inv.trigger == InvocationTrigger::IntegrationFix
                        && inv.status == InvocationStatus::Queued
                    {
                        inv.status = InvocationStatus::Cancelled;
                        inv.ended_at = Some(now);
                        inv.error = Some(
                            "cancelled because the operator discarded the conflicted member state"
                                .to_string(),
                        );
                    }
                }
                let cancelled_fixes: std::collections::HashSet<String> = crew
                    .invocations
                    .iter()
                    .filter(|inv| {
                        inv.member == member
                            && inv.trigger == InvocationTrigger::IntegrationFix
                            && inv.status == InvocationStatus::Cancelled
                    })
                    .map(|inv| inv.id.clone())
                    .collect();
                if let Some(q) = crew.queues.get_mut(member) {
                    q.retain(|id| !cancelled_fixes.contains(id));
                }
                let pending_ask = crew
                    .integration_blockers
                    .get(member)
                    .and_then(|b| b.pending_ask_id.clone());
                crew.integration_blockers.remove(member);
                let chain_id = crew
                    .invocation(&blocker.since_invocation)
                    .map(|inv| inv.chain_id.clone())
                    .or_else(|| {
                        crew.chains
                            .values()
                            .rev()
                            .find(|c| c.status == ChainStatus::Active)
                            .map(|c| c.id.clone())
                    })
                    .unwrap_or_else(|| "system".to_string());
                let seq = crew.alloc_seq();
                crew.messages.push(CrewMessage {
                    id: format!("msg-{seq}"),
                    seq,
                    author: "system".to_string(),
                    to: Vec::new(),
                    reply_to: None,
                    kind: CrewMessageKind::System,
                    body: format!(
                        "Discarded unintegrated work of @{member}; committed state is archived on branch '{archive_branch}'. The member worktree was reset to the Crew trunk."
                    ),
                    artifacts: Vec::new(),
                    invocation: None,
                    chain_id,
                    created_at: now,
                    metrics: None,
                    integration: Some(record.clone()),
                });
                crew.bump_version();
                pending_ask
            };
            if let Some(ask_id) = pending_ask {
                resolve_ask_wait_and_check_barrier(
                    st,
                    &ask_id,
                    AskWaitStatus::Failed,
                    None,
                    Some(format!(
                        "@{member}'s conflicted work was discarded by the operator; no answer was integrated"
                    )),
                    Vec::new(),
                    now,
                );
            }
        });
        self.wake();
        Ok(serde_json::json!({
            "member": member,
            "status": "discarded",
            "archive_branch": archive_branch,
            "integration": record,
        }))
    }

    /// Operator action: land the integrated Crew trunk onto its target branch.
    pub async fn land_crew_trunk(
        &self,
        mode: Option<crate::config::CrewLandMode>,
        message: Option<String>,
    ) -> Result<serde_json::Value, CrewError> {
        let (_flow, config, project_cwd) = self.require_worktree_crew()?;
        let run_dir = self.tracked.out_dir.clone();
        let run_id = self.run_id();
        let mode = mode.unwrap_or(config.land_mode);
        // `land.members` is an authorization list for participant-initiated
        // landing (P2), not a filter of which already-integrated work lands.
        let integration_mutex = self.integration_lock.clone();
        let _integration_guard = integration_mutex.lock().await;
        let result = tokio::task::spawn_blocking(move || {
            let mut trunk = crate::crew::workspace::CrewTrunk::ensure(
                &run_dir,
                &project_cwd,
                &run_id,
                config.land_target.as_deref(),
            )?;
            crate::crew::workspace::land_trunk(&mut trunk, mode, message.as_deref())
        })
        .await;
        let outcome = match result {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(e)) => {
                return Err(CrewError::conflict(
                    "land_failed",
                    format!("landing crew trunk: {e:#}"),
                ))
            }
            Err(e) => {
                return Err(CrewError::Internal(format!(
                    "crew land worker failed to join: {e}"
                )))
            }
        };
        let commit = outcome.commit.clone();
        let body = if outcome.already_up_to_date {
            format!(
                "Crew trunk is already up to date with target '{}' ({}); no land commit created.",
                outcome.target, outcome.target_before
            )
        } else {
            format!(
                "Crew trunk landed on '{}' as {} ({:?}).",
                outcome.target,
                commit.as_deref().unwrap_or("?"),
                outcome.mode
            )
        };
        let now = now_secs();
        self.emitter.mutate_control(|st| {
            let Some(crew) = st.crew.as_mut() else {
                return;
            };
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
                body,
                artifacts: Vec::new(),
                invocation: None,
                chain_id,
                created_at: now,
                metrics: None,
                integration: None,
            });
            crew.bump_version();
        });
        Ok(serde_json::json!({
            "status": if outcome.already_up_to_date { "already-up-to-date" } else { "landed" },
            "target": outcome.target,
            "mode": outcome.mode,
            "target_before": outcome.target_before,
            "commit": outcome.commit,
            "trunk_head": outcome.trunk_head,
        }))
    }

    /// Participant-side landing (P2): commit the calling member's current
    /// mid-turn state as a checkpoint, integrate that checkpoint under the
    /// Crew-wide mutex, then land the whole trunk atomically. Authorization is
    /// both scope-based (`crew-land`) and config-based (`crew.land.members`).
    pub async fn agent_land_crew_trunk(
        &self,
        claims: &AgentClaims,
        mode: Option<crate::config::CrewLandMode>,
        message: Option<String>,
    ) -> Result<serde_json::Value, CrewError> {
        let Some(inv_id) = claims.invocation_id.clone() else {
            return Err(CrewError::forbidden(
                "missing_invocation_claim",
                "agent token is not bound to a Crew invocation",
            ));
        };
        let member = claims.node_id.clone();
        let (flow, config, project_cwd) = self.require_worktree_crew()?;
        if !claims.has_scope(AgentScope::CrewLand) {
            return Err(CrewError::forbidden(
                "missing_land_scope",
                "agent token does not include the crew-land scope",
            ));
        }
        if !config.land_members.iter().any(|m| m == &member) {
            return Err(CrewError::forbidden(
                "land_not_allowed",
                format!("crew member '@{member}' is not listed in crew.land.members"),
            ));
        }
        let Some(task) = flow.tasks.iter().find(|t| t.id == member).cloned() else {
            return Err(CrewError::forbidden(
                "unknown_member",
                format!("unknown crew member '{member}'"),
            ));
        };
        if !Self::use_member_worktree(&task, &config) {
            return Err(CrewError::bad(
                "member_not_integrated",
                format!("crew member '@{member}' uses an explicit non-worktree workspace"),
            ));
        }
        self.emitter.read(|st| {
            let inv = st.crew.as_ref().and_then(|c| c.invocation(&inv_id));
            if inv.is_none_or(|i| i.member != member || !i.status.is_running()) {
                return Err(CrewError::forbidden(
                    "inactive_invocation",
                    format!("invocation '{inv_id}' is not actively running for '@{member}'"),
                ));
            }
            Ok(())
        })?;

        let run_dir = self.tracked.out_dir.clone();
        let run_id = self.run_id();
        let land_mode = mode.unwrap_or(config.land_mode);
        let integration_mutex = self.integration_lock.clone();
        let inv_for_checkpoint = inv_id.clone();
        let member_for_checkpoint = member.clone();
        let result = {
            let _integration_guard = integration_mutex.lock().await;
            tokio::task::spawn_blocking(move || {
                let mut trunk = crate::crew::workspace::CrewTrunk::ensure(
                    &run_dir,
                    &project_cwd,
                    &run_id,
                    config.land_target.as_deref(),
                )?;
                let checkout = crate::crew::workspace::existing_member_checkout(
                    &trunk,
                    &project_cwd,
                    &member_for_checkpoint,
                )?;
                let turn = crate::crew::workspace::turn_commit_with_summary(
                    &checkout,
                    &trunk.run_id,
                    &inv_for_checkpoint,
                    Some("checkpoint land"),
                )?;
                let integration = crate::crew::workspace::integrate_member(
                    &mut trunk,
                    &checkout,
                    &inv_for_checkpoint,
                    &config.union_paths,
                )?;
                if integration.status != IntegrationStatus::Integrated {
                    let detail = if integration.status == IntegrationStatus::Conflict {
                        format!(
                            "checkpoint integration conflicts in {}",
                            if integration.conflict_files.is_empty() {
                                "(unreported files)".to_string()
                            } else {
                                integration.conflict_files.join(", ")
                            }
                        )
                    } else {
                        integration
                            .error
                            .clone()
                            .unwrap_or_else(|| "unknown integration error".to_string())
                    };
                    return Err(anyhow::anyhow!(
                        "participant checkpoint was committed but could not be integrated into the Crew trunk: {detail}"
                    ));
                }
                let outcome = crate::crew::workspace::land_trunk(
                    &mut trunk,
                    land_mode,
                    message.as_deref(),
                )?;
                Ok::<_, anyhow::Error>((outcome, integration, turn.commit))
            })
            .await
        };
        let (outcome, integration, checkpoint_commit) = match result {
            Ok(Ok(parts)) => parts,
            Ok(Err(e)) => {
                return Err(CrewError::conflict(
                    "land_failed",
                    format!("participant crew land: {e:#}"),
                ))
            }
            Err(e) => {
                return Err(CrewError::Internal(format!(
                    "participant crew land worker failed to join: {e}"
                )))
            }
        };

        if integration.status == IntegrationStatus::Integrated {
            self.adopt_pending_integration_ask(&member, &inv_id);
        }
        let commit = outcome.commit.clone();
        let body = if outcome.already_up_to_date {
            format!(
                "Crew trunk is already up to date with target '{}' ({}); checkpoint land requested by @{member} created no land commit.",
                outcome.target, outcome.target_before
            )
        } else {
            format!(
                "Crew trunk landed on '{}' as {} ({:?}) after a checkpoint requested by @{member}.",
                outcome.target,
                commit.as_deref().unwrap_or("?"),
                outcome.mode
            )
        };
        let now = now_secs();
        self.emitter.mutate_control(|st| {
            let Some(crew) = st.crew.as_mut() else {
                return;
            };
            if integration.status == IntegrationStatus::Integrated {
                crew.integration_blockers.remove(&member);
            }
            let chain_id = crew
                .invocation(&inv_id)
                .map(|i| i.chain_id.clone())
                .or_else(|| {
                    crew.chains
                        .values()
                        .rev()
                        .find(|c| c.status == ChainStatus::Active)
                        .map(|c| c.id.clone())
                })
                .unwrap_or_else(|| "system".to_string());
            let seq = crew.alloc_seq();
            crew.messages.push(CrewMessage {
                id: format!("msg-{seq}"),
                seq,
                author: "system".to_string(),
                to: Vec::new(),
                reply_to: None,
                kind: CrewMessageKind::System,
                body,
                artifacts: Vec::new(),
                invocation: Some(inv_id.clone()),
                chain_id,
                created_at: now,
                metrics: None,
                integration: Some(integration.clone()),
            });
            crew.bump_version();
        });
        Ok(serde_json::json!({
            "status": if outcome.already_up_to_date { "already-up-to-date" } else { "landed" },
            "target": outcome.target,
            "mode": outcome.mode,
            "target_before": outcome.target_before,
            "commit": outcome.commit,
            "trunk_head": outcome.trunk_head,
            "participant": member,
            "invocation": inv_id,
            "checkpoint_commit": checkpoint_commit,
            "integration": integration,
        }))
    }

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
                integration: None,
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

    /// Operator retry of a failed invocation (crew failover): re-arms the same
    /// trigger message, chain and ask linkage as a fresh `Queued` invocation,
    /// optionally after swapping the member's harness/model. Unlike
    /// `send_user_message` this preserves `fulfills_ask_id`/`chain_id`/`hop_index`
    /// so ask routing and hop accounting stay intact; the retried turn always
    /// starts a fresh session (a provider failure may have poisoned the resume
    /// state, and a pair swap makes the old session meaningless anyway).
    pub fn retry_invocation(
        &self,
        inv_id: &str,
        pair: Option<CrewRetryPair>,
    ) -> Result<CrewInvocation, CrewError> {
        // Validate and snapshot the failed invocation before mutating.
        let (failed_inv, current_pair) = self.emitter.read(|st| {
            let Some(crew) = st.crew.as_ref() else {
                return Err(CrewError::bad("not_crew", "run has no Crew state"));
            };
            let Some(inv) = crew.invocation(inv_id) else {
                return Err(CrewError::not_found(
                    "unknown_invocation",
                    format!("no invocation '{inv_id}'"),
                ));
            };
            if inv.status != InvocationStatus::Failed {
                return Err(CrewError::conflict(
                    "invocation_not_failed",
                    format!(
                        "invocation '{inv_id}' is {}, only failed invocations can be retried",
                        inv.status.as_str()
                    ),
                ));
            }
            let Some(node) = st.nodes.get(&inv.member) else {
                return Err(CrewError::not_found(
                    "unknown_member",
                    format!("no crew member '{}'", inv.member),
                ));
            };
            if node.status.is_active() {
                return Err(CrewError::conflict(
                    "member_busy",
                    format!(
                        "member '@{}' is {} — wait for it or stop it before retrying",
                        inv.member,
                        node.status.label()
                    ),
                ));
            }
            if crew
                .chains
                .get(&inv.chain_id)
                .is_some_and(|c| c.status == ChainStatus::Stopped)
            {
                return Err(CrewError::conflict(
                    "chain_stopped",
                    "the chain that produced this invocation is stopped",
                ));
            }
            let current_pair = (node.harness.clone(), node.model.clone());
            Ok((inv.clone(), current_pair))
        })?;
        let member = failed_inv.member.clone();

        // Optional harness/model swap goes through the ordinary pending-task
        // edit path so session reset, node fields and flow persistence behave
        // exactly like a member edit. Absent fields keep the member's current
        // pair; `model: null` clears it.
        if let Some(p) = pair {
            let harness = p.harness.unwrap_or_else(|| current_pair.0.clone());
            let model = p.model.unwrap_or_else(|| current_pair.1.clone());
            let conn =
                crate::connectors::resolve(&harness, self.tracked.flow.harnesses.get(&harness))
                    .map_err(|e| CrewError::bad("invalid_pair", e.to_string()))?;
            if !conn.is_agent || (model.is_some() && !conn.supports_model) {
                return Err(CrewError::bad(
                    "invalid_pair",
                    format!("'{}' is not a valid agent harness/model pair", harness),
                ));
            }
            let mut task = self.tracked.task(&member).ok_or_else(|| {
                CrewError::not_found("unknown_member", format!("no crew member '{member}'"))
            })?;
            task.harness = harness;
            task.model = model;
            self.tracked
                .update_pending_task(&self.emitter, task, self.tracked.flow.permission_mode)
                .map_err(|e| CrewError::bad("member_edit_rejected", e))?;
        }

        let mut outcome: Result<CrewInvocation, CrewError> =
            Err(CrewError::Internal("uninitialized".into()));
        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                outcome = Err(CrewError::bad("not_crew", "run is not a Crew"));
                return false;
            };
            // Re-check inside the mutation: the member may have been re-activated
            // or the chain stopped between the read pass and now.
            if st.nodes.get(&member).is_some_and(|n| n.status.is_active())
                || crew
                    .chains
                    .get(&failed_inv.chain_id)
                    .is_some_and(|c| c.status == ChainStatus::Stopped)
            {
                outcome = Err(CrewError::conflict(
                    "member_busy",
                    format!("member '@{member}' changed state before the retry could be queued"),
                ));
                return false;
            }
            let retry_in_flight = crew.invocations.iter().any(|i| {
                i.member == member
                    && i.trigger_message == failed_inv.trigger_message
                    && !i.status.is_terminal()
            });
            if retry_in_flight {
                outcome = Err(CrewError::conflict(
                    "retry_in_flight",
                    format!("a retry of invocation '{inv_id}' is already queued or running"),
                ));
                return false;
            }

            let now = now_secs();
            let inv_seq = crew.alloc_seq();
            let mut inv = failed_inv.clone();
            inv.id = format!("inv-{inv_seq}");
            inv.seq = inv_seq;
            inv.attempt_nonce = None;
            inv.status = InvocationStatus::Queued;
            inv.queued_at = now;
            inv.started_at = None;
            inv.ended_at = None;
            inv.result_message = None;
            inv.error = None;
            inv.tokens = None;
            inv.cost_usd = None;
            inv.artifacts = Vec::new();
            inv.explicit_reply_message = None;
            inv.reserved_ask_resume = false;
            inv.paused_by_gate = false;
            inv.operator_forced = true;
            inv.fresh_session = true;
            inv.team_updates = None;
            inv.workspace_note = None;
            inv.integration = None;
            if let Some(node) = st.nodes.get(&member) {
                inv.harness = node.harness.clone();
                inv.model = node.model.clone();
            }
            let pair_desc = format!(
                "{}{}",
                inv.harness,
                inv.model
                    .as_deref()
                    .map(|m| format!("/{m}"))
                    .unwrap_or_default()
            );
            crew.queues
                .entry(member.clone())
                .or_default()
                .insert(0, inv.id.clone());
            crew.invocations.push(inv.clone());
            let msg_seq = crew.alloc_seq();
            crew.messages.push(CrewMessage {
                id: format!("msg-{msg_seq}"),
                seq: msg_seq,
                author: "system".to_string(),
                to: Vec::new(),
                reply_to: None,
                kind: CrewMessageKind::System,
                body: format!(
                    "@{member}: failed invocation {} retried on {pair_desc}.",
                    failed_inv.id
                ),
                artifacts: Vec::new(),
                invocation: Some(inv.id.clone()),
                chain_id: inv.chain_id.clone(),
                created_at: now,
                metrics: None,
                integration: None,
            });
            crew.bump_version();
            outcome = Ok(inv);
            true
        });
        if outcome.is_ok() {
            self.wake();
        }
        outcome
    }

    fn crew_config(&self) -> ResolvedCrewConfig {
        self.emitter.read(|st| {
            st.crew
                .as_ref()
                .map(|c| c.config.clone())
                .unwrap_or_default()
        })
    }

    fn flow_project_cwd(flow: &crate::config::Flow) -> PathBuf {
        flow.cwd
            .as_deref()
            .map(crate::artifacts::absolute)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
    }

    fn use_member_worktree(task: &crate::config::Task, config: &ResolvedCrewConfig) -> bool {
        config.workspace == CrewWorkspaceMode::Worktree
            && task.cwd.is_none()
            && !matches!(task.workspace, Some(Workspace::Flow | Workspace::Task))
    }

    fn worktree_lock_path(&self, member: &str) -> PathBuf {
        self.tracked
            .out_dir
            .join("worktrees")
            .join(crate::artifacts::sanitize_component(member))
    }

    fn post_system_notice(
        &self,
        chain_id: &str,
        invocation: Option<String>,
        body: String,
        integration: Option<IntegrationRecord>,
    ) {
        let now = now_secs();
        self.emitter.mutate_control(|st| {
            let Some(crew) = st.crew.as_mut() else {
                return;
            };
            if crew.messages.iter().any(|m| {
                m.kind == CrewMessageKind::System && m.chain_id == chain_id && m.body == body
            }) {
                return;
            }
            let seq = crew.alloc_seq();
            crew.messages.push(CrewMessage {
                id: format!("msg-{seq}"),
                seq,
                author: "system".to_string(),
                to: Vec::new(),
                reply_to: None,
                kind: CrewMessageKind::System,
                body,
                artifacts: Vec::new(),
                invocation,
                chain_id: chain_id.to_string(),
                created_at: now,
                metrics: None,
                integration,
            });
            crew.bump_version();
        });
    }

    /// P2 upstream synchronisation: before a user-rooted worktree turn starts,
    /// fold an advanced target branch into the Zori-owned trunk. Conflicts are
    /// non-fatal by design: the chain continues on the old trunk (ADR §10).
    async fn sync_upstream_before_user_chain(
        &self,
        project_cwd: PathBuf,
        crew_config: ResolvedCrewConfig,
        chain_id: String,
    ) {
        let run_dir = self.tracked.out_dir.clone();
        let run_id = self.run_id();
        let integration_mutex = self.integration_lock.clone();
        let result = {
            let _integration_guard = integration_mutex.lock().await;
            tokio::task::spawn_blocking(move || {
                let mut trunk = crate::crew::workspace::CrewTrunk::ensure(
                    &run_dir,
                    &project_cwd,
                    &run_id,
                    crew_config.land_target.as_deref(),
                )?;
                crate::crew::workspace::sync_upstream(&mut trunk, &crew_config.union_paths)
            })
            .await
        };
        match result {
            Ok(Ok(crate::crew::workspace::UpstreamSyncOutcome::Conflict {
                target_head,
                conflict_files,
            })) => {
                self.post_system_notice(
                    &chain_id,
                    None,
                    format!(
                        "Upstream target advanced to {target_head}, but merging it into the Crew trunk conflicts in {}; this chain continues on the previous Crew trunk state.",
                        if conflict_files.is_empty() {
                            "(unreported files)".to_string()
                        } else {
                            conflict_files.join(", ")
                        }
                    ),
                    None,
                );
            }
            Ok(Ok(
                crate::crew::workspace::UpstreamSyncOutcome::Current { .. }
                | crate::crew::workspace::UpstreamSyncOutcome::Merged { .. },
            )) => {}
            Ok(Err(e)) => {
                self.post_system_notice(
                    &chain_id,
                    None,
                    format!(
                        "Upstream target synchronisation failed before this chain started: {e:#}. The chain continues on the previous Crew trunk state."
                    ),
                    None,
                );
            }
            Err(e) => {
                self.post_system_notice(
                    &chain_id,
                    None,
                    format!(
                        "Upstream target synchronisation worker failed to join: {e}. The chain continues on the previous Crew trunk state."
                    ),
                    None,
                );
            }
        }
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
        let crew_config = self.crew_config();
        let member_worktree = Self::use_member_worktree(&task, &crew_config);
        let (invocation_trigger, integration_conflict_files) = self.emitter.read(|st| {
            let Some(crew) = st.crew.as_ref() else {
                return (None, Vec::new());
            };
            let trigger = crew.invocation(inv_id).map(|i| i.trigger);
            let conflict_files = if trigger == Some(InvocationTrigger::IntegrationFix) {
                crew.integration_blockers
                    .get(member)
                    .map(|b| b.conflict_files.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            (trigger, conflict_files)
        });
        let project_cwd = Self::flow_project_cwd(&flow);
        let cwd_path = if member_worktree {
            self.worktree_lock_path(member)
        } else if task.workspace == Some(Workspace::Task) {
            self.tracked.art.dirs.work_dir(&task.id)
        } else {
            task.cwd
                .as_deref()
                .or(flow.cwd.as_deref())
                .map(crate::artifacts::absolute)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
        };
        if member_worktree && invocation_trigger == Some(InvocationTrigger::User) {
            if let Some(chain_id) = self.emitter.read(|st| {
                st.crew
                    .as_ref()
                    .and_then(|c| c.invocation(inv_id))
                    .map(|i| i.chain_id.clone())
            }) {
                self.sync_upstream_before_user_chain(
                    project_cwd.clone(),
                    crew_config.clone(),
                    chain_id,
                )
                .await;
            }
        }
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

        // In worktree mode the member checkout is part of the execution
        // environment: create/sync it before prompt construction so both the
        // harness cwd and the prompt-visible workspace note are stable.
        let mut member_checkout: Option<crate::crew::workspace::MemberCheckout> = None;
        if member_worktree {
            let run_dir = self.tracked.out_dir.clone();
            let project_cwd_for_prepare = project_cwd.clone();
            let crew_config_for_prepare = crew_config.clone();
            let member_for_prepare = member.to_string();
            let run_id_for_prepare = self.run_id();
            let integration_fix_prepare =
                invocation_trigger == Some(InvocationTrigger::IntegrationFix);
            let integration_conflict_files_for_prepare = integration_conflict_files.clone();
            // Preparation only reads the trunk head and mutates the member's own
            // branch/worktree. Per ADR §8 the integration mutex is deliberately
            // not taken while cwd_guard is held; it is reserved for post-capture
            // trunk mutation after `drop(cwd_guard)`.
            let prepared = {
                tokio::task::spawn_blocking(move || {
                    let mut trunk = crate::crew::workspace::CrewTrunk::ensure(
                        &run_dir,
                        &project_cwd_for_prepare,
                        &run_id_for_prepare,
                        crew_config_for_prepare.land_target.as_deref(),
                    )?;
                    if integration_fix_prepare {
                        crate::crew::workspace::prepare_member_for_integration_fix(
                            &mut trunk,
                            &project_cwd_for_prepare,
                            &member_for_prepare,
                            &crew_config_for_prepare.link_ignored,
                            &crew_config_for_prepare.union_paths,
                            integration_conflict_files_for_prepare,
                        )
                    } else {
                        crate::crew::workspace::prepare_member(
                            &mut trunk,
                            &project_cwd_for_prepare,
                            &member_for_prepare,
                            &crew_config_for_prepare.link_ignored,
                            &crew_config_for_prepare.union_paths,
                        )
                    }
                })
                .await
            };
            let checkout = match prepared {
                Ok(Ok(checkout)) => checkout,
                Ok(Err(e)) => {
                    self.settle_invocation_failure(
                        member,
                        inv_id,
                        TaskStatus::Failed,
                        InvocationStatus::Failed,
                        format!("preparing crew member worktree: {e:#}"),
                    );
                    guard.release();
                    return;
                }
                Err(e) => {
                    self.settle_invocation_failure(
                        member,
                        inv_id,
                        TaskStatus::Failed,
                        InvocationStatus::Failed,
                        format!("preparing crew member worktree failed to join: {e}"),
                    );
                    guard.release();
                    return;
                }
            };
            let contributors = if checkout.trunk_contributors.is_empty() {
                "none yet".to_string()
            } else {
                checkout
                    .trunk_contributors
                    .iter()
                    .map(|member| format!("@{member}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let note = format!(
                "mode: crew worktree\npath: {}\nbranch: {}\ntrunk: {} at {}\nintegrated work visible from: {}\nrules: edit inside this checkout; do not pull/merge upstream or push, rewrite, or delete zori-managed branches",
                checkout.path.display(),
                checkout.branch,
                checkout.trunk_branch,
                checkout.trunk_head_at_prepare,
                contributors,
            );
            self.emitter.mutate_control(|st| {
                if let Some(crew) = st.crew.as_mut() {
                    if let Some(inv) = crew.invocation_mut(inv_id) {
                        inv.workspace_note = Some(note);
                    }
                    crew.bump_version();
                }
            });
            member_checkout = Some(checkout);
        }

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
                    workspace: if let Some(ref checkout) = member_checkout {
                        WorkspaceStrategy::CrewWorktree {
                            capture_git_diff: !read_only,
                            cwd: checkout.cwd.clone(),
                        }
                    } else {
                        WorkspaceStrategy::CrewShared {
                            capture_git_diff: !read_only,
                        }
                    },
                    token_grant: TokenGrant {
                        scopes: {
                            let mut scopes = AgentScope::crew();
                            if crew_config.land_members.iter().any(|m| m == member) {
                                scopes.push(AgentScope::CrewLand);
                            }
                            scopes
                        },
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
                    handoff_from: None,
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

        // Worktree mode: first make the member branch self-contained, then fold
        // exactly that branch into the trunk under the Crew-wide integration mutex.
        // Shared mode intentionally keeps the old capture-and-route-only behaviour.
        let mut integration_record: Option<IntegrationRecord> = None;
        if member_worktree && !read_only {
            if let Ok(outcome) = &final_outcome {
                if outcome.status == TaskStatus::Done {
                    if let Some(checkout) = member_checkout.clone() {
                        let run_dir = self.tracked.out_dir.clone();
                        let project_cwd_for_integrate = project_cwd.clone();
                        let crew_config_for_integrate = crew_config.clone();
                        let inv_for_integrate = inv_id.to_string();
                        let turn_summary = outcome.reply.clone();
                        let run_id_for_integrate = self.run_id();
                        let integration_mutex = self.integration_lock.clone();
                        let integrated = {
                            let _integration_guard = integration_mutex.lock().await;
                            tokio::task::spawn_blocking(move || {
                                let mut trunk = crate::crew::workspace::CrewTrunk::ensure(
                                    &run_dir,
                                    &project_cwd_for_integrate,
                                    &run_id_for_integrate,
                                    crew_config_for_integrate.land_target.as_deref(),
                                )?;
                                let turn = crate::crew::workspace::turn_commit_with_summary(
                                    &checkout,
                                    &trunk.run_id,
                                    &inv_for_integrate,
                                    Some(&turn_summary),
                                )?;
                                let record = crate::crew::workspace::integrate_member(
                                    &mut trunk,
                                    &checkout,
                                    &inv_for_integrate,
                                    &crew_config_for_integrate.union_paths,
                                )?;
                                Ok::<_, anyhow::Error>((record, turn.recovered_branch_switch))
                            })
                            .await
                        };
                        let mut recovered_branch_switch = false;
                        let record = match integrated {
                            Ok(Ok((record, recovered))) => {
                                recovered_branch_switch = recovered;
                                record
                            }
                            Ok(Err(e)) => IntegrationRecord {
                                status: IntegrationStatus::Error,
                                from: None,
                                to: None,
                                conflict_files: Vec::new(),
                                error: Some(format!("{e:#}")),
                            },
                            Err(e) => IntegrationRecord {
                                status: IntegrationStatus::Error,
                                from: None,
                                to: None,
                                conflict_files: Vec::new(),
                                error: Some(format!("integration worker failed to join: {e}")),
                            },
                        };
                        if recovered_branch_switch {
                            self.emitter.append_turn(
                                member,
                                Role::System,
                                "[crew] agent switched branch or detached HEAD; final tree was preserved as a squash commit on the member branch".to_string(),
                            );
                        }
                        integration_record = Some(record);
                    }
                }
            }
        }

        if integration_record
            .as_ref()
            .is_some_and(|r| r.status == IntegrationStatus::Integrated)
        {
            self.adopt_pending_integration_ask(member, inv_id);
        }
        let integration_for_problem = integration_record.clone();
        match final_outcome {
            Ok(outcome) => {
                self.finalize_invocation_outcome(member, inv_id, outcome, integration_record)
            }
            Err((task_status, inv_status, reason)) => {
                self.settle_invocation_failure(member, inv_id, task_status, inv_status, reason);
            }
        }
        if let Some(record) = integration_for_problem {
            if matches!(
                record.status,
                IntegrationStatus::Conflict | IntegrationStatus::Error
            ) {
                self.handle_integration_problem(
                    member,
                    inv_id,
                    member_checkout.as_ref().map(|c| c.path.as_path()),
                    &record,
                    false,
                );
            }
        }
        guard.release();
    }

    /// Let an operator-driven recovery turn answer a consultation orphaned by
    /// exhausted integration-fix attempts. The ask remains unanswered while the
    /// work is absent from trunk; once the operator resolves the merge and the
    /// same member integrates successfully through an explicit user turn, that
    /// integrated turn is the first trustworthy answer.
    fn adopt_pending_integration_ask(&self, member: &str, inv_id: &str) {
        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                return false;
            };
            let Some(ask_id) = crew
                .integration_blockers
                .get(member)
                .and_then(|b| b.pending_ask_id.clone())
            else {
                return false;
            };
            if crew
                .invocation(inv_id)
                .and_then(|i| i.fulfills_ask_id.as_ref())
                .is_some()
            {
                return false;
            }
            let Some(wait) = crew.ask_waits.get(&ask_id) else {
                return false;
            };
            if wait.status != AskWaitStatus::Waiting || wait.target_member != member {
                return false;
            }
            let orphaned_fix = crew
                .invocation(&wait.target_invocation)
                .is_some_and(|target| {
                    target.trigger == InvocationTrigger::IntegrationFix
                        && target.status.is_terminal()
                });
            if !orphaned_fix {
                return false;
            }
            if let Some(wait) = crew.ask_waits.get_mut(&ask_id) {
                wait.target_invocation = inv_id.to_string();
            }
            if let Some(inv) = crew.invocation_mut(inv_id) {
                inv.fulfills_ask_id = Some(ask_id);
            }
            crew.bump_version();
            true
        });
    }

    /// P2 conflict automation: keep the member queue blocked behind one
    /// system-generated integration-fix turn. The original turn remains visible
    /// in Team Chat, but open asks are retargeted to the fix invocation because
    /// conflicted work is not yet an answer present in the integration trunk.
    fn handle_integration_problem(
        &self,
        member: &str,
        inv_id: &str,
        checkout_path: Option<&std::path::Path>,
        record: &IntegrationRecord,
        operator_forced: bool,
    ) {
        let now = now_secs();
        let mut wake = false;
        self.emitter.mutate_control_if_changed(|st| {
            let Some(crew) = st.crew.as_mut() else {
                return false;
            };
            let Some(parent_inv) = crew.invocation(inv_id).cloned() else {
                return false;
            };

            {
                let blocker = crew
                    .integration_blockers
                    .entry(member.to_string())
                    .or_insert_with(|| IntegrationBlocker {
                        since_invocation: inv_id.to_string(),
                        status: record.status,
                        conflict_files: Vec::new(),
                        error: None,
                        fix_attempts: 0,
                        pending_ask_id: None,
                        updated_at: now,
                    });
                blocker.status = record.status;
                if !record.conflict_files.is_empty() {
                    blocker.conflict_files = record.conflict_files.clone();
                }
                blocker.error = record.error.clone();
                blocker.updated_at = now;
            }

            // If a fix is already queued/running (for example after an unusual
            // external integration attempt), do not enqueue duplicates.
            let fix_in_flight = crew.invocations.iter().any(|inv| {
                inv.member == member
                    && inv.trigger == InvocationTrigger::IntegrationFix
                    && matches!(
                        inv.status,
                        InvocationStatus::Queued
                            | InvocationStatus::Running
                            | InvocationStatus::WaitingOperator
                    )
            });
            if fix_in_flight {
                return false;
            }

            let chain_snapshot = crew.chains.get(&parent_inv.chain_id).cloned();
            let attempts_used = crew
                .integration_blockers
                .get(member)
                .map(|b| b.fix_attempts)
                .unwrap_or(0);
            let max_attempts = crew.config.fix_attempts;
            let location = checkout_path
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "the member worktree".to_string());
            let conflict_files = if record.conflict_files.is_empty() {
                "(not reported)".to_string()
            } else {
                record.conflict_files.join(", ")
            };

            let mut escalation_reason: Option<String> = None;
            let mut budget_exhausted = false;
            if chain_snapshot
                .as_ref()
                .is_none_or(|ch| ch.status == ChainStatus::Stopped)
            {
                escalation_reason = Some("its chain is stopped".to_string());
            } else if crew.auto_paused && !operator_forced {
                escalation_reason = Some("Crew autonomy is already paused".to_string());
            } else if attempts_used >= max_attempts && !operator_forced {
                escalation_reason = Some(format!(
                    "automatic integration-fix attempts are exhausted ({attempts_used}/{max_attempts})"
                ));
            } else if let Some(ch) = chain_snapshot.as_ref() {
                let projected = ch
                    .autonomous_hops_used
                    .saturating_add(ch.reserved_ask_resumes)
                    .saturating_add(1);
                if !operator_forced
                    && (ch.status == ChainStatus::BudgetExhausted
                        || projected > ch.autonomous_hops_limit)
                {
                    budget_exhausted = true;
                    escalation_reason = Some(format!(
                        "the autonomous hop budget cannot pay for one integration-fix turn ({}/{} used, {} reserved)",
                        ch.autonomous_hops_used, ch.autonomous_hops_limit, ch.reserved_ask_resumes
                    ));
                }
            }

            if let Some(reason) = escalation_reason {
                crew.auto_paused = true;
                for inv in &mut crew.invocations {
                    if inv.status == InvocationStatus::Queued && inv.trigger != InvocationTrigger::User
                    {
                        inv.paused_by_gate = true;
                    }
                }
                if budget_exhausted {
                    if let Some(ch) = crew.chains.get_mut(&parent_inv.chain_id) {
                        ch.status = ChainStatus::BudgetExhausted;
                        ch.updated_at = Some(now);
                    }
                }
                let body = if record.status == IntegrationStatus::Conflict {
                    format!(
                        "Crew trunk integration conflict in @{member} turn {inv_id} could not be fixed automatically because {reason}. Conflicting files: {conflict_files}. Autonomous communication is paused. Operator actions: use Workspace/Trunk to retry the fix or discard+archive the member state; alternatively resolve the open merge in {location} and commit it, then send @{member} a user message so Zori can close and integrate the branch."
                    )
                } else {
                    format!(
                        "Crew trunk integration error in @{member} turn {inv_id} could not be fixed automatically because {reason}: {}. Autonomous communication is paused. Inspect {location} and correct the workspace, then send @{member} a user message to retry integration.",
                        record.error.as_deref().unwrap_or("unknown error")
                    )
                };
                let seq = crew.alloc_seq();
                crew.messages.push(CrewMessage {
                    id: format!("msg-{seq}"),
                    seq,
                    author: "system".to_string(),
                    to: Vec::new(),
                    reply_to: None,
                    kind: CrewMessageKind::System,
                    body,
                    artifacts: Vec::new(),
                    invocation: Some(inv_id.to_string()),
                    chain_id: parent_inv.chain_id.clone(),
                    created_at: now,
                    metrics: None,
                    integration: Some(record.clone()),
                });
                crew.bump_version();
                return true;
            }

            // Transfer an unanswered consultation to the fix turn. The original
            // conflicted reply stays visible in chat, but does not resolve the ask.
            let transferred_ask = if parent_inv.status == InvocationStatus::Done {
                crew.invocation_mut(inv_id)
                    .and_then(|inv| inv.fulfills_ask_id.take())
            } else {
                // A WaitingReply invocation may itself be waiting on a fan-out.
                // The fix only unblocks integration; the original invocation
                // still owns the upstream consultation until its full answer.
                None
            };

            let fix_seq = crew.alloc_seq();
            let fix_id = format!("inv-{fix_seq}");
            let msg_seq = crew.alloc_seq();
            let msg_id = format!("msg-{msg_seq}");
            let task = if record.status == IntegrationStatus::Conflict {
                format!(
                    "Automatic integration-fix task for @{member}: resolve the merge conflict already open in the member worktree. Conflicting files: {conflict_files}. Inspect `git status` and `git log --merge`, edit the conflicted files, `git add` the resolutions, run the relevant checks when available, and finish the turn. Do not pull/merge upstream or rewrite zori-managed branches. Zori will close the merge, commit the resolution, integrate it into the Crew trunk, and then release the member queue."
                )
            } else {
                format!(
                    "Automatic integration-fix task for @{member}: inspect and correct the member worktree after trunk integration error: {}. Finish the turn when the worktree is consistent; do not pull/merge upstream or rewrite zori-managed branches.",
                    record.error.as_deref().unwrap_or("unknown error")
                )
            };
            let paused = crew.auto_paused && !operator_forced;
            let node = st.nodes.get(member).cloned();
            let Some(node) = node else {
                return false;
            };
            let fix_inv = CrewInvocation {
                id: fix_id.clone(),
                seq: fix_seq,
                member: member.to_string(),
                attempt_nonce: None,
                trigger: InvocationTrigger::IntegrationFix,
                trigger_message: msg_id.clone(),
                initiated_by: "system".to_string(),
                parent_invocation: Some(inv_id.to_string()),
                fulfills_ask_id: transferred_ask.clone(),
                chain_id: parent_inv.chain_id.clone(),
                hop_index: parent_inv.hop_index.saturating_add(1),
                ask_depth: parent_inv.ask_depth,
                fresh_session: false,
                paused_by_gate: paused,
                status: InvocationStatus::Queued,
                harness: node.harness.clone(),
                model: node.model.clone(),
                input_artifacts: parent_inv.artifacts.clone(),
                artifacts: Vec::new(),
                result_message: None,
                error: None,
                queued_at: now,
                started_at: None,
                ended_at: None,
                tokens: None,
                cost_usd: None,
                operator_forced,
                wait_for_parent_finish: false,
                explicit_reply_message: None,
                ask_resume_waits: Vec::new(),
                reserved_ask_resume: false,
                team_updates: None,
                workspace_note: None,
                integration: None,
            };
            if let Some(ref ask_id) = transferred_ask {
                if let Some(wait) = crew.ask_waits.get_mut(ask_id) {
                    if wait.status == AskWaitStatus::Waiting {
                        wait.target_member = member.to_string();
                        wait.target_invocation = fix_id.clone();
                        if let Some(blocker) = crew.integration_blockers.get_mut(member) {
                            blocker.pending_ask_id = Some(ask_id.clone());
                        }
                    }
                }
            }
            if let Some(ch) = crew.chains.get_mut(&parent_inv.chain_id) {
                ch.autonomous_hops_used = ch.autonomous_hops_used.saturating_add(1);
                ch.updated_at = Some(now);
            }
            if let Some(blocker) = crew.integration_blockers.get_mut(member) {
                blocker.fix_attempts = blocker.fix_attempts.saturating_add(1);
                blocker.updated_at = now;
            }
            crew.messages.push(CrewMessage {
                id: msg_id.clone(),
                seq: msg_seq,
                author: "system".to_string(),
                to: vec![member.to_string()],
                reply_to: None,
                kind: CrewMessageKind::System,
                body: task,
                artifacts: Vec::new(),
                invocation: Some(fix_id.clone()),
                chain_id: parent_inv.chain_id.clone(),
                created_at: now,
                metrics: None,
                integration: Some(record.clone()),
            });
            crew.queues
                .entry(member.to_string())
                .or_default()
                .insert(0, fix_id);
            crew.invocations.push(fix_inv);
            crew.bump_version();
            wake = true;
            true
        });
        if wake {
            self.wake();
        }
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
        let invocation_trigger = self.emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(inv_id))
                .map(|inv| inv.trigger)
        });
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
                integration: inv.integration.clone(),
            });
            if let Some(inv_mut) = crew.invocation_mut(inv_id) {
                inv_mut.result_message = Some(msg_id.clone());
            }
            if let Some(ref ask_id) = inv.fulfills_ask_id {
                // A failed integration-fix does not answer the consultation.
                // The fix scheduler either retargets the wait to another fix
                // attempt or leaves it open for operator-directed recovery.
                if inv.trigger != InvocationTrigger::IntegrationFix {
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
            }
            if let Some(crew) = st.crew.as_mut() {
                crew.refresh_chain_status(&inv.chain_id, now);
                crew.bump_version();
            }
        });
        if invocation_trigger == Some(InvocationTrigger::IntegrationFix)
            && inv_status == InvocationStatus::Failed
        {
            let record = IntegrationRecord {
                status: IntegrationStatus::Error,
                from: None,
                to: None,
                conflict_files: Vec::new(),
                error: Some(format!("integration-fix execution failed: {reason}")),
            };
            self.handle_integration_problem(member, inv_id, None, &record, false);
        }
    }

    fn finalize_invocation_outcome(
        &self,
        member: &str,
        inv_id: &str,
        outcome: crate::runner::core::TurnOutcome,
        integration_record: Option<IntegrationRecord>,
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
        let upstream_marker = outcome
            .crew_upstream
            .as_ref()
            .map(crate::crew::diff::CrewUpstreamCapture::chat_marker);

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
            if let Some(inv_mut) = crew.invocation_mut(inv_id) {
                inv_mut.integration = integration_record.clone();
            }
            if let Some(ref record) = integration_record {
                if record.status == IntegrationStatus::Integrated {
                    crew.integration_blockers.remove(member);
                } else {
                    let blocker = crew
                        .integration_blockers
                        .entry(member.to_string())
                        .or_insert_with(|| IntegrationBlocker {
                            since_invocation: inv_id.to_string(),
                            status: record.status,
                            conflict_files: Vec::new(),
                            error: None,
                            fix_attempts: 0,
                            pending_ask_id: None,
                            updated_at: now,
                        });
                    blocker.status = record.status;
                    if !record.conflict_files.is_empty() {
                        blocker.conflict_files = record.conflict_files.clone();
                    }
                    blocker.error = record.error.clone();
                    blocker.updated_at = now;
                }
            }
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
                        if let Some(ref marker) = upstream_marker {
                            m.body = append_upstream_marker(std::mem::take(&mut m.body), marker);
                        }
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
                        m.integration = integration_record.clone();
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
                        if let Some(ref marker) = upstream_marker {
                            m.body = append_upstream_marker(std::mem::take(&mut m.body), marker);
                        }
                        for aid in &chat_artifacts {
                            if !m.artifacts.contains(aid) {
                                m.artifacts.push(aid.clone());
                            }
                        }
                        m.metrics = Some(metrics);
                        m.integration = integration_record.clone();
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
                    let body = if let Some(ref marker) = upstream_marker {
                        append_upstream_marker(body, marker)
                    } else {
                        body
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
                        integration: integration_record.clone(),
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
                    let integration_problem = integration_record.as_ref().is_some_and(|r| {
                        matches!(
                            r.status,
                            IntegrationStatus::Conflict | IntegrationStatus::Error
                        )
                    });
                    // P2: a conflicted answer is visible in Team Chat, but it is
                    // not an answer about work present in trunk. Keep the wait
                    // open; `handle_integration_problem` retargets it to the
                    // system-generated integration-fix invocation.
                    if !integration_problem {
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
        operator_forced: false,
        wait_for_parent_finish: false,
        explicit_reply_message: None,
        ask_resume_waits: wait_ids,
        reserved_ask_resume: false,
        team_updates: None,
        workspace_note: None,
        integration: None,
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

    // In worktree mode the branch is the archive; the checkout itself is only
    // a mutable execution sandbox and is removed with the member (ADR §7).
    if st
        .crew
        .as_ref()
        .is_some_and(|c| c.config.workspace == CrewWorkspaceMode::Worktree)
    {
        let flow = tracked.effective_flow();
        let project_cwd = CrewCoordinator::flow_project_cwd(&flow);
        for member in removed {
            if let Err(e) = crate::crew::workspace::remove_member_checkout(
                &tracked.out_dir,
                &project_cwd,
                member,
            ) {
                eprintln!("warning: removing worktree for crew member '{member}': {e:#}");
            }
        }
    }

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

    let flow_crew_config = ResolvedCrewConfig::from_flow(flow);
    let crew = snap
        .crew
        .get_or_insert_with(|| CrewState::from_config(flow_crew_config.clone(), false));
    if crew.config.workspace != flow_crew_config.workspace {
        crew.config.workspace = flow_crew_config.workspace;
        // The filesystem meaning of member cwd changes with the mode. Treat a
        // durable flow/state divergence the same as a migration: native agent
        // sessions must not resume against assumptions from the other mode.
        for node in snap.nodes.values_mut() {
            node.session = None;
        }
        changed = true;
    }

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
                    integration: None,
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

fn append_upstream_marker(body: String, marker: &str) -> String {
    if body.contains(marker) {
        return body;
    }
    if body.trim().is_empty() {
        marker.to_string()
    } else {
        format!("{}\n\n{}", body.trim_end(), marker)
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
            failover: None,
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
