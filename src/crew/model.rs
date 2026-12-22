//! Persistent Crew state model embedded in [`crate::state::RunState::crew`].

use std::collections::{BTreeMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};

use crate::config::ResolvedCrewConfig;
use crate::state::TokenUsage;

fn is_false(v: &bool) -> bool {
    !*v
}

/// One member as another member last saw it (ADR §4.5(B) `## Team updates`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CrewRosterEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrewState {
    /// Monotonic version incremented on every logical Crew mutation.
    #[serde(default)]
    pub version: u64,
    /// Monotonic sequence counter for generating ids (`msg-N`, `inv-N`, etc.).
    #[serde(default)]
    pub next_seq: u64,
    /// When true, autonomous inter-agent invocations (`ask`/`handoff`/`ask-resume`)
    /// stay queued instead of starting; user-triggered invocations still start.
    #[serde(default)]
    pub auto_paused: bool,
    /// Resolved Crew scheduler/budget settings.
    #[serde(default)]
    pub config: ResolvedCrewConfig,
    /// Chronological Team Chat timeline.
    #[serde(default)]
    pub messages: Vec<CrewMessage>,
    /// Registry of every member invocation.
    #[serde(default)]
    pub invocations: Vec<CrewInvocation>,
    /// Registry of Crew artifacts (`output.md`, `changes.diff`, `published/*`).
    #[serde(default)]
    pub artifacts: BTreeMap<String, CrewArtifact>,
    /// Chains rooted at each user message.
    #[serde(default)]
    pub chains: BTreeMap<String, CrewChain>,
    /// Per-member FIFO queues of pending `invocation_id`s.
    #[serde(default)]
    pub queues: BTreeMap<String, Vec<String>>,
    /// Open and resolved `ask` consultation barriers.
    #[serde(default)]
    pub ask_waits: BTreeMap<String, AskWait>,
    /// The roster (id + role of every member) as it stood when the member last
    /// claimed a turn; the next claim renders the delta against it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roster_seen: BTreeMap<String, Vec<CrewRosterEntry>>,
    /// Members whose latest trunk integration is not present in trunk because
    /// a conflict/error left an open member-side merge. While present, only
    /// `integration-fix` invocations may run for that member (ADR P2).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub integration_blockers: BTreeMap<String, IntegrationBlocker>,
}

impl CrewState {
    pub fn from_config(config: ResolvedCrewConfig, auto_paused: bool) -> Self {
        Self {
            auto_paused,
            config,
            ..Self::default()
        }
    }

    pub fn alloc_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    pub fn bump_version(&mut self) -> u64 {
        self.version = self.version.saturating_add(1);
        self.version
    }

    pub fn invocation(&self, id: &str) -> Option<&CrewInvocation> {
        self.invocations.iter().find(|inv| inv.id == id)
    }

    pub fn invocation_mut(&mut self, id: &str) -> Option<&mut CrewInvocation> {
        self.invocations.iter_mut().find(|inv| inv.id == id)
    }

    pub fn message(&self, id: &str) -> Option<&CrewMessage> {
        self.messages.iter().find(|msg| msg.id == id)
    }

    pub fn message_mut(&mut self, id: &str) -> Option<&mut CrewMessage> {
        self.messages.iter_mut().find(|msg| msg.id == id)
    }

    /// Count active (in-progress) invocations for `member` (`Running` or `WaitingOperator`).
    pub fn active_invocation_for(&self, member: &str) -> Option<&CrewInvocation> {
        self.invocations
            .iter()
            .rev()
            .find(|inv| inv.member == member && inv.status.is_running())
    }

    /// Count open `Waiting` ask-waits owned by `member` as the asker.
    pub fn waiting_replies_for(&self, member: &str) -> usize {
        self.ask_waits
            .values()
            .filter(|w| w.asker_member == member && w.status == AskWaitStatus::Waiting)
            .count()
    }

    /// Whether `member` currently has an invocation parked in `WaitingReply`.
    pub fn has_waiting_reply(&self, member: &str) -> bool {
        self.invocations
            .iter()
            .any(|inv| inv.member == member && inv.status == InvocationStatus::WaitingReply)
    }

    /// Count total currently running/operator-waiting invocations across the crew.
    pub fn active_invocation_count(&self) -> usize {
        self.invocations
            .iter()
            .filter(|inv| inv.status.is_running())
            .count()
    }

    /// Whether any work is currently running or dispatchable right now.
    pub fn has_live_work(&self) -> bool {
        if self.invocations.iter().any(|inv| inv.status.is_running()) {
            return true;
        }
        self.invocations.iter().any(|inv| {
            inv.status == InvocationStatus::Queued
                && (!self.auto_paused || inv.trigger == InvocationTrigger::User)
        })
    }

    /// Detect whether adding an `ask` wait edge `asker -> target` would form a
    /// cycle in the directed graph of active `AskWaitStatus::Waiting` waits.
    /// Returns the cycle path `asker -> target -> ... -> asker` if detected.
    pub fn detect_ask_cycle(&self, asker: &str, target: &str) -> Option<Vec<String>> {
        if asker == target {
            return Some(vec![asker.to_string(), target.to_string()]);
        }
        let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for w in self.ask_waits.values() {
            if w.status == AskWaitStatus::Waiting {
                adj.entry(w.asker_member.as_str())
                    .or_default()
                    .push(w.target_member.as_str());
            }
        }
        // BFS from `target` looking for `asker`.
        let mut visited: HashSet<&str> = HashSet::new();
        let mut parent: BTreeMap<&str, &str> = BTreeMap::new();
        let mut queue: VecDeque<&str> = VecDeque::new();
        visited.insert(target);
        queue.push_back(target);
        while let Some(cur) = queue.pop_front() {
            if let Some(neighbors) = adj.get(cur) {
                for &next in neighbors {
                    if next == asker {
                        let mut path = vec![asker.to_string()];
                        let mut rev = vec![cur];
                        let mut p = cur;
                        while let Some(&prev) = parent.get(p) {
                            rev.push(prev);
                            p = prev;
                        }
                        rev.reverse();
                        for node in rev {
                            path.push(node.to_string());
                        }
                        path.push(asker.to_string());
                        return Some(path);
                    }
                    if visited.insert(next) {
                        parent.insert(next, cur);
                        queue.push_back(next);
                    }
                }
            }
        }
        None
    }

    /// Early ping-pong handoff loop detector (§6.4): returns true if within
    /// `chain_id` the exact pair `(from, to)` has already performed `>= 2`
    /// handoffs since the last user message.
    pub fn detect_handoff_loop(&self, chain_id: &str, from: &str, to: &str) -> bool {
        let mut consecutive_same_pair = 0usize;
        for msg in self.messages.iter().rev() {
            if msg.chain_id != chain_id {
                continue;
            }
            if msg.kind == CrewMessageKind::User {
                break;
            }
            if msg.kind == CrewMessageKind::Handoff
                && msg.author == from
                && msg.to.iter().any(|t| t == to)
            {
                consecutive_same_pair += 1;
                if consecutive_same_pair >= 2 {
                    return true;
                }
            }
        }
        false
    }

    /// Recompute `chain.status` for a single chain if it is still `Active`.
    pub fn refresh_chain_status(&mut self, chain_id: &str, now: u64) {
        let has_open_inv = self.invocations.iter().any(|inv| {
            inv.chain_id == chain_id
                && matches!(
                    inv.status,
                    InvocationStatus::Queued
                        | InvocationStatus::Running
                        | InvocationStatus::WaitingOperator
                        | InvocationStatus::WaitingReply
                )
        });
        let has_open_wait = self
            .ask_waits
            .values()
            .any(|w| w.chain_id == chain_id && w.status == AskWaitStatus::Waiting);
        if let Some(chain) = self.chains.get_mut(chain_id) {
            if chain.status == ChainStatus::Active && !has_open_inv && !has_open_wait {
                chain.status = ChainStatus::Completed;
                chain.updated_at = Some(now);
            }
        }
    }

    /// Build the O(1) compact summary embedded into `/ui-events` frames (§4.3).
    pub fn compact_summary(&self) -> CompactCrewSummary {
        let last_message_seq = self.messages.last().map_or(0, |m| m.seq);
        let last_invocation_seq = self.invocations.last().map_or(0, |i| i.seq);
        let mut active_invocations = BTreeMap::new();
        for inv in &self.invocations {
            if inv.status.is_running() {
                active_invocations.insert(
                    inv.member.clone(),
                    CompactActiveInvocation {
                        id: inv.id.clone(),
                        chain_id: inv.chain_id.clone(),
                        trigger: inv.trigger,
                        status: inv.status,
                        attempt_nonce: inv.attempt_nonce.clone(),
                    },
                );
            }
        }
        let mut waiting_replies: BTreeMap<String, usize> = BTreeMap::new();
        for w in self.ask_waits.values() {
            if w.status == AskWaitStatus::Waiting {
                *waiting_replies.entry(w.asker_member.clone()).or_insert(0) += 1;
            }
        }
        let queues: BTreeMap<String, Vec<String>> = self
            .queues
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let active_chains = self
            .chains
            .values()
            .filter(|c| c.status == ChainStatus::Active)
            .map(|c| CompactActiveChain {
                id: c.id.clone(),
                root_message: c.root_message.clone(),
                hops_used: c.autonomous_hops_used,
                hops_limit: c.autonomous_hops_limit,
                status: c.status,
            })
            .collect();
        CompactCrewSummary {
            version: self.version,
            auto_paused: self.auto_paused,
            messages_count: self.messages.len(),
            last_message_seq,
            invocations_count: self.invocations.len(),
            last_invocation_seq,
            artifacts_count: self.artifacts.len(),
            queues,
            active_invocations,
            waiting_replies,
            active_chains,
            workspace: self.config.workspace,
            integration_blockers: self.integration_blockers.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrewMessageKind {
    User,
    Ask,
    Handoff,
    Reply,
    Result,
    System,
}

impl CrewMessageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Ask => "ask",
            Self::Handoff => "handoff",
            Self::Reply => "reply",
            Self::Result => "result",
            Self::System => "system",
        }
    }
}

/// Result of folding one member turn into the Zori-owned Crew trunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IntegrationStatus {
    Integrated,
    Conflict,
    Error,
    /// The operator deliberately abandoned the member's unintegrated branch
    /// state after archiving it; this resolves older conflict/error blockers.
    Discarded,
}

impl IntegrationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Integrated => "integrated",
            Self::Conflict => "conflict",
            Self::Error => "error",
            Self::Discarded => "discarded",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationRecord {
    pub status: IntegrationStatus,
    /// Trunk commit before this integration attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// New trunk commit after a successful integration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewMessage {
    pub id: String,
    pub seq: u64,
    pub author: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    pub kind: CrewMessageKind,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<String>,
    pub chain_id: String,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<CrewMessageMetrics>,
    /// Trunk integration outcome for the invocation that produced this message
    /// (`crew.workspace: worktree` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<IntegrationRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewMessageMetrics {
    pub status: String,
    pub elapsed_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_nonce: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvocationStatus {
    Queued,
    Running,
    WaitingOperator,
    WaitingReply,
    Done,
    Failed,
    Stopped,
    Cancelled,
}

impl InvocationStatus {
    pub fn is_running(self) -> bool {
        matches!(self, Self::Running | Self::WaitingOperator)
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Done | Self::Failed | Self::Stopped | Self::Cancelled
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::WaitingOperator => "waiting-operator",
            Self::WaitingReply => "waiting-reply",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvocationTrigger {
    User,
    Ask,
    Handoff,
    AskResume,
    /// System-generated member turn that resolves an open integration merge in
    /// the member's own worktree (ADR crew-worktrees P2).
    IntegrationFix,
}

impl InvocationTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Ask => "ask",
            Self::Handoff => "handoff",
            Self::AskResume => "ask-resume",
            Self::IntegrationFix => "integration-fix",
        }
    }
}

/// Persistent blocker for one member's unresolved integration conflict/error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrationBlocker {
    pub since_invocation: String,
    pub status: IntegrationStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Number of automatic integration-fix turns already scheduled.
    #[serde(default)]
    pub fix_attempts: u32,
    /// Consultation left unanswered because integration failed. If automatic
    /// fixing escalates to the operator, the next successful integration for
    /// this member may adopt and answer it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_ask_id: Option<String>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewInvocation {
    pub id: String,
    pub seq: u64,
    pub member: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_nonce: Option<String>,
    pub trigger: InvocationTrigger,
    pub trigger_message: String,
    pub initiated_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_invocation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fulfills_ask_id: Option<String>,
    pub chain_id: String,
    pub hop_index: u32,
    pub ask_depth: u32,
    pub fresh_session: bool,
    pub paused_by_gate: bool,
    pub status: InvocationStatus,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_artifacts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub queued_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Explicitly authorized by the operator (currently conflict retry). Such
    /// an integration-fix may run while general Crew autonomy remains paused.
    #[serde(default, skip_serializing_if = "is_false")]
    pub operator_forced: bool,
    /// When true, the scheduler waits for `parent_invocation` to settle its
    /// current turn (fixing `output.md` and `changes.diff`) before starting.
    #[serde(default, skip_serializing_if = "is_false")]
    pub wait_for_parent_finish: bool,
    /// Explicit `--reply`/`--result` message id posted via `/crew/say` during
    /// this invocation, preventing duplicate auto-summary publication on exit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_reply_message: Option<String>,
    /// AskWait ids resolved into this `AskResume` invocation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask_resume_waits: Vec<String>,
    /// Whether this invocation has reserved a chain hop slot for its `AskResume` barrier.
    #[serde(default, skip_serializing_if = "is_false")]
    pub reserved_ask_resume: bool,
    /// `## Team updates` block for a native resume: how the crew changed
    /// since this member's previous turn (ADR §4.5(B)); fixed at claim time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_updates: Option<String>,
    /// Prompt-visible workspace assignment for this invocation. For worktree
    /// mode this names the stable member worktree and branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_note: Option<String>,
    /// Trunk integration outcome recorded when this invocation finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<IntegrationRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewArtifact {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub mime: String,
    pub bytes: u64,
    pub sha256: String,
    pub member: String,
    pub invocation_id: String,
    pub attempt_nonce: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChainStatus {
    Active,
    Completed,
    Stopped,
    BudgetExhausted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewChain {
    pub id: String,
    pub root_message: String,
    pub autonomous_hops_used: u32,
    #[serde(default)]
    pub reserved_ask_resumes: u32,
    pub autonomous_hops_limit: u32,
    pub status: ChainStatus,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AskWaitStatus {
    Waiting,
    Answered,
    Failed,
    Stopped,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskWait {
    pub id: String,
    pub chain_id: String,
    pub asker_member: String,
    pub asker_invocation: String,
    pub ask_message_id: String,
    pub ask_depth: u32,
    pub target_member: String,
    pub target_invocation: String,
    pub status: AskWaitStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reply_artifacts: Vec<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactCrewSummary {
    pub version: u64,
    pub auto_paused: bool,
    #[serde(default)]
    pub workspace: crate::config::CrewWorkspaceMode,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub integration_blockers: BTreeMap<String, IntegrationBlocker>,
    pub messages_count: usize,
    pub last_message_seq: u64,
    pub invocations_count: usize,
    pub last_invocation_seq: u64,
    pub artifacts_count: usize,
    pub queues: BTreeMap<String, Vec<String>>,
    pub active_invocations: BTreeMap<String, CompactActiveInvocation>,
    pub waiting_replies: BTreeMap<String, usize>,
    pub active_chains: Vec<CompactActiveChain>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactActiveInvocation {
    pub id: String,
    pub chain_id: String,
    pub trigger: InvocationTrigger,
    pub status: InvocationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_nonce: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactActiveChain {
    pub id: String,
    pub root_message: String,
    pub hops_used: u32,
    pub hops_limit: u32,
    pub status: ChainStatus,
}
