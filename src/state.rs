//! Observable state shared by the terminal and the web console. Each node
//! carries its result, session handle, and transcript. The console persists
//! snapshots to `state.json` and streams them to the browser.
//!
//! Publication is split by consumer. Mutations publish lightweight revision
//! notices instead of cloning the whole run. Legacy CLI/API consumers still read
//! complete [`RunState`] snapshots, while browser SSE uses a compact projection
//! coalesced before serialization and shared by equally scoped subscribers.
//! `RunState` remains `Serialize`/`Deserialize` so the exact same full shape
//! feeds `GET /api/runs/:id`, legacy `/events`, saved-run recovery, artifacts,
//! and the terminal `state.json` on disk.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

/// Lifecycle of a whole run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunStatus {
    /// Created but not yet executing.
    Created,
    /// A level is executing right now.
    Running,
    /// Every node reached a terminal state and none hard-failed.
    Completed,
    /// Execution finished with at least one hard failure.
    Failed,
    /// The operator stopped the run: a required node never finished, but
    /// nothing failed — a stop is a deliberate end, not an error.
    Stopped,
}

/// Lifecycle of one DAG node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskStatus {
    /// Awaiting dependencies or initial scheduling.
    Pending,
    /// A driver owns the node and is preparing or waiting for execution.
    Queued,
    /// The child has started, or a built-in is executing in process.
    Running,
    /// Execution ended. The driver is collecting output or deciding the next turn.
    Supervising,
    /// Completed successfully; `output` holds its stdout.
    Done,
    /// Failed (non-zero exit, timeout, or spawn error).
    Failed,
    /// Skipped because a dependency did not complete.
    Skipped,
    /// Completed earlier, but an upstream node was steered since, so its
    /// captured output is no longer derived from the current upstream values.
    /// The human re-runs it (or the run re-runs all stale nodes) to refresh.
    Stale,
    /// The agent asked the operator a question (`ASK:`) and the run is
    /// parked waiting for the answer (`ask` holds it). Not terminal: the
    /// answer queues a turn in the same session. Consumers await its result.
    Waiting,
    /// Stopped by the operator (a run- or node-level stop): the child was
    /// killed with its process group and the attempt settled deliberately —
    /// not a failure, so it never counts toward a retry. The recorded
    /// session handle survives, so a steer can resume the same session (D12).
    Stopped,
}

impl TaskStatus {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            TaskStatus::Done
                | TaskStatus::Failed
                | TaskStatus::Skipped
                | TaskStatus::Stale
                | TaskStatus::Stopped
        )
    }
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Running | Self::Supervising | Self::Waiting
        )
    }

    /// Statuses in which an open question can still be answered: while the
    /// turn streams, while its verdict is decided, and while it is parked.
    pub fn accepts_answers(&self) -> bool {
        matches!(self, Self::Running | Self::Supervising | Self::Waiting)
    }

    pub fn label(&self) -> &'static str {
        match self {
            TaskStatus::Pending => "pending",
            TaskStatus::Queued => "queued",
            TaskStatus::Running => "running",
            TaskStatus::Supervising => "supervising",
            TaskStatus::Done => "done",
            TaskStatus::Failed => "failed",
            TaskStatus::Skipped => "skipped",
            TaskStatus::Stale => "stale",
            TaskStatus::Waiting => "waiting",
            TaskStatus::Stopped => "stopped",
        }
    }
}

/// Who authored a transcript turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Agent,
    Human,
    /// zori itself: a watchdog nudge, a canned unattended answer, a
    /// "waiting for the operator" note. Recorded so the transcript tells
    /// the truth about who said what — an automated action must never
    /// masquerade as the human.
    System,
}

/// One message in a node's conversation: an agent turn or a human steering turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub role: Role,
    pub text: String,
    /// Unix seconds when the turn was recorded.
    pub ts: u64,
}

/// Separate thought/reasoning block streamed by an ACP agent (kept out of the final answer).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThoughtEntry {
    pub text: String,
    pub ts: u64,
}

/// Structured tool call streamed by an ACP agent (`tool_call` / `tool_call_update`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCallNode {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    pub ts: u64,
}

/// How to resume this node's agent session, per harness family.
///
/// ACP harnesses share one canonical handle (`kind: "acp"`). The custom
/// deserializer below keeps the pre-generalization wire shapes readable:
/// legacy `devin` handles become `Acp { harness: "devin" }`, and legacy
/// one-shot `opencode` handles become `Acp { harness: "opencode" }` so they
/// can be continued through `opencode acp`'s `session/load`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SessionRef {
    /// coddy: a print-run under an isolated sessions dir, reopened by id.
    Coddy {
        /// The `-sessions-dir` root that isolates this run.
        sessions_dir: PathBuf,
        /// The fixed `-session-id` this node's session was created under.
        session_id: String,
    },
    /// codex: a thread captured from `codex exec --json`'s `thread.started`.
    Codex { thread_id: String },
    /// Claude Code: the `session_id` from its print-mode JSONL stream.
    Claude { session_id: String },
    /// pi: a session created under an isolated `--session-dir` with a fixed
    /// `--session-id`; `--session <id>` reopens it with full context.
    Pi {
        /// The `--session-dir` root that isolates this run.
        sessions_dir: PathBuf,
        /// The fixed `--session-id` (echoed in the JSON-mode session header).
        session_id: String,
    },
    /// Qwen Code resumes the project-scoped `session_id` from stream-json.
    Qwen { session_id: String },
    /// Antigravity resumes the `conversation_id` from stream-json via `--resume`.
    Agy { conversation_id: String },
    /// An Agent Client Protocol session resumed via `session/load`.
    Acp { harness: String, id: String },
    /// The `echo` harness: a scripted fake session, keyed by task id. Steering
    /// it just appends turns and replies with a canned echo — no model, which
    /// is what lets the whole steering path be tested in CI.
    Echo,
    /// The previous attempt holds the conversation prompt and the agent's reply.
    Transcript { attempt: String },
    /// A harness zori does not know how to resume; steering is disabled.
    Opaque { detail: String },
}

impl<'de> Deserialize<'de> for SessionRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(tag = "kind", rename_all = "kebab-case")]
        enum SessionRefWire {
            Coddy {
                sessions_dir: PathBuf,
                session_id: String,
            },
            Codex {
                thread_id: String,
            },
            /// Pre-ACP one-shot OpenCode wire format. OpenCode stores the
            /// backing session under the same id, so new binaries resume it
            /// through ACP `session/load` instead of the removed `run -s` path.
            Opencode {
                session_id: String,
            },
            Claude {
                session_id: String,
            },
            Pi {
                sessions_dir: PathBuf,
                session_id: String,
            },
            Qwen {
                session_id: String,
            },
            Agy {
                conversation_id: String,
            },
            /// Pre-generalization Devin ACP wire format.
            Devin {
                id: String,
            },
            Acp {
                harness: String,
                id: String,
            },
            Echo,
            Transcript {
                attempt: String,
            },
            Opaque {
                detail: String,
            },
        }

        Ok(match SessionRefWire::deserialize(deserializer)? {
            SessionRefWire::Coddy {
                sessions_dir,
                session_id,
            } => SessionRef::Coddy {
                sessions_dir,
                session_id,
            },
            SessionRefWire::Codex { thread_id } => SessionRef::Codex { thread_id },
            SessionRefWire::Opencode { session_id } => SessionRef::Acp {
                harness: "opencode".into(),
                id: session_id,
            },
            SessionRefWire::Claude { session_id } => SessionRef::Claude { session_id },
            SessionRefWire::Pi {
                sessions_dir,
                session_id,
            } => SessionRef::Pi {
                sessions_dir,
                session_id,
            },
            SessionRefWire::Qwen { session_id } => SessionRef::Qwen { session_id },
            SessionRefWire::Agy { conversation_id } => SessionRef::Agy { conversation_id },
            SessionRefWire::Devin { id } => SessionRef::Acp {
                harness: "devin".into(),
                id,
            },
            SessionRefWire::Acp { harness, id } => SessionRef::Acp { harness, id },
            SessionRefWire::Echo => SessionRef::Echo,
            SessionRefWire::Transcript { attempt } => SessionRef::Transcript { attempt },
            SessionRefWire::Opaque { detail } => SessionRef::Opaque { detail },
        })
    }
}

/// Progress counters for a node, surfaced as the card's progress bar. Bytes/
/// lines come from the captured output streams (see `SharedBuf`), elapsed from
/// the wall clock between start and now/finish.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Progress {
    pub bytes: usize,
    pub lines: usize,
    pub elapsed_secs: u64,
    /// Local activity events while a harness is quiet on stdout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_events: Option<usize>,
    /// The newest human-readable output line (the card's live activity).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub activity: String,
}

/// A question stays in the snapshot after delivery, timeout, or restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OperatorQuestion {
    pub id: usize,
    pub text: String,
    pub options: Vec<String>,
    pub inline: bool,
    pub answer: Option<String>,
    pub closed: bool,
}

/// Lifecycle of a flow the supermodel *proposed* from a chat — the artifact
/// that carries the "propose → confirm → run" gate. The model only ever
/// **proposes** a graph (a fenced ` ```zori-flow ` block in its reply); zori
/// validates it server-side and only launches it when the operator clicks Run.
/// The model can never start it itself, which is the whole point of the split.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProposalStatus {
    /// Just extracted from the model's reply, awaiting the operator.
    Proposed,
    /// The operator launched it: `run_id` names the child flow run.
    Launched,
    /// The operator dismissed it; a newer block supersedes it anyway.
    Rejected,
}

/// The node details shown on a proposal card, even if the draft fails validation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposalNode {
    pub id: String,
    pub harness: String,
    pub model: Option<String>,
    pub depends_on: Vec<String>,
}

/// One proposed flow, extracted from a chat node's latest agent reply and
/// validated by zori. Lives on the chat node so the console renders it as a
/// card bound to the transcript (a proposal is *part of the dialogue*, not a
/// loose file), and so a re-render is a pure function of the snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowProposal {
    /// The exact YAML the model wrote inside the fence.
    pub raw: String,
    /// FNV-1a hash of `raw` (trimmed). The launch endpoint re-checks it so a
    /// proposal validated a moment ago can't be swapped under the Run click.
    pub hash: String,
    /// Server verdict from [`crate::proposal::validate`]: does zori accept it.
    pub valid: bool,
    /// Human-readable validation failures (empty when `valid`).
    pub errors: Vec<String>,
    /// Non-fatal notes — e.g. `${inputs.k}` nothing supplies yet (legitimate
    /// if the operator means to pass `--input` at run time).
    pub warnings: Vec<String>,
    /// The DAG level plan when valid — the console can sketch it without
    /// re-reading the YAML.
    #[serde(default)]
    pub levels: Vec<Vec<String>>,
    /// The parsed graph as JSON when `valid` — the same shape `/api/flows/open`
    /// returns, so the console can put the proposal straight onto the canvas
    /// without re-parsing the YAML. `None` on invalid proposals and proposals
    /// stored by older builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec: Option<serde_json::Value>,
    /// Read-only node details, including dependencies implied by output references.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<Vec<ProposalNode>>,
    /// Index of the agent turn that produced the proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<usize>,
    /// The graph this proposal merges against on the canvas: the agent's last
    /// accepted graph (the previous valid proposal's `spec`), or — for a first
    /// proposal — the board the operator shipped with the turn. The console's
    /// three-way merge needs the common ancestor: with the raw turn board as
    /// the base, an edit made BEFORE sending would sit inside the base and a
    /// reply echoing the pre-edit value could revert it; after a chat reopen
    /// the client has no board history at all. `None` on invalid proposals and
    /// for proposals stored by older builds (the client falls back to its
    /// send-time snapshot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<serde_json::Value>,
    /// Unix seconds when the operator put this proposal on the canvas. For a
    /// Proposed proposal, `None` means it is still the planner's active one;
    /// placing it does not consume it, so Run and Reject remain available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placed_at: Option<u64>,
    /// How many auto-fix continuation turns zori has spent asking the model to
    /// repair an invalid block. Bounded so a looping model can't spin the run.
    pub fix_rounds: u32,
    pub status: ProposalStatus,
    /// The child flow run once launched (`run_id`), else `None`.
    pub run_id: Option<String>,
    /// Unix seconds when this proposal was last extracted/updated.
    pub ts: u64,
}

/// One executed turn, from a successful spawn (or built-in execution)
/// through the supervisor's decision. A parked question can extend beyond it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AttemptSpan {
    pub started_at: u64,
    pub ended_at: Option<u64>,
    /// The attempt's outcome, independent of the node's eventual status.
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_ended_at: Option<u64>,
    /// Attempt artifact nonce (`r0`, `t…`) for modes that keep per-attempt history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    /// Crew invocation correlation id; absent on Pipeline attempts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_id: Option<String>,
    /// Half-open transcript slice `[turn_start, turn_end)` belonging to this attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_start: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_end: Option<usize>,
    /// Half-open thought slice `[thought_start, thought_end)` belonging to this attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_start: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought_end: Option<usize>,
    /// Half-open tool-call slice `[tool_start, tool_end)` belonging to this attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_start: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_end: Option<usize>,
}

/// Metadata attached to a newly opened execution span. Pipeline passes the
/// default (and therefore keeps the legacy `state.json` shape byte-stable);
/// Crew passes its nonce/invocation so the detail journal can be sliced per attempt.
#[derive(Debug, Clone, Default)]
pub(crate) struct AttemptStart {
    pub nonce: Option<String>,
    pub invocation_id: Option<String>,
}

/// The compare gate's durable summary: how many repair rounds were sent,
/// which transcript turn carried the newest block, and how the latest server
/// resolution came out. The full report is recomputed by the compare endpoint;
/// this mark only lets a snapshot consumer know whether one exists.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareMark {
    pub fix_rounds: u32,
    pub turn: usize,
    pub unanchored: u32,
    pub state: String,
}

/// Token counts reported by the harness CLI.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cached: Option<u64>,
    pub reasoning: Option<u64>,
}

impl TokenUsage {
    pub(crate) fn add(&mut self, usage: Self) {
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        add_reported(&mut self.cached, usage.cached, u64::saturating_add);
        add_reported(&mut self.reasoning, usage.reasoning, u64::saturating_add);
    }
}

pub(crate) fn add_reported<T: Copy>(
    total: &mut Option<T>,
    reported: Option<T>,
    add: impl FnOnce(T, T) -> T,
) {
    if let Some(value) = reported {
        *total = Some(total.map_or(value, |prior| add(prior, value)));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskMetrics {
    pub secs: u64,
    pub attempts: u32,
    pub nudges: u32,
    pub retries: u32,
    pub asks: u32,
    pub timeouts: u32,
    #[serde(default, skip_serializing_if = "crate::config::is_zero_u32")]
    pub handoffs: u32,
    pub verdict: Option<String>,
    pub tokens: Option<TokenUsage>,
    pub cost_usd: Option<f64>,
    pub usage_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_fallback: Option<String>,
    /// Latest classified failure observed by this node. Kept after a later
    /// success as provenance of what the recovery had to overcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<crate::watchdog::FailureInfo>,
}

impl Default for TaskMetrics {
    fn default() -> Self {
        Self {
            secs: 0,
            attempts: 0,
            nudges: 0,
            retries: 0,
            asks: 0,
            timeouts: 0,
            handoffs: 0,
            verdict: None,
            tokens: None,
            cost_usd: None,
            usage_source: "none".into(),
            workspace_fallback: None,
            last_failure: None,
        }
    }
}

impl TaskMetrics {
    pub(crate) fn record_usage(
        &mut self,
        source: &str,
        tokens: Option<TokenUsage>,
        cost: Option<f64>,
    ) {
        if tokens.is_some() || cost.is_some() {
            self.usage_source = if self.usage_source == "none" || self.usage_source == source {
                source.into()
            } else {
                "best-effort".into()
            };
        }
        if let Some(tokens) = tokens {
            self.tokens
                .get_or_insert_with(TokenUsage::default)
                .add(tokens);
        }
        add_reported(&mut self.cost_usd, cost, |a, b| a + b);
    }
}

/// One blinded derby arm: the letter the judge saw and the real dependency it
/// meant. Stored server-side and revealed only in the resolved report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DerbyBlinding {
    pub letter: String,
    pub dep: String,
}

/// The derby gate's durable per-attempt summary. Its shape mirrors the compare
/// mark, plus the blind arm assignment that must survive reloads and repair
/// rounds byte-for-byte.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerbyMark {
    pub fix_rounds: u32,
    pub turn: usize,
    pub unanchored: u32,
    pub state: String,
    #[serde(default)]
    pub blinding: Vec<DerbyBlinding>,
}

/// Structured verdict kinds a reviewer can submit for a target node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Approved,
    ChangesRequested,
    Blocked,
}

impl VerdictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Blocked => "blocked",
        }
    }
}

/// Severity of one structured review finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    Blocker,
    High,
    Medium,
    Low,
    Info,
}

impl FindingSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Info => "info",
        }
    }
}

/// One machine-readable review finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub severity: FindingSeverity,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// A structured verdict submitted by a reviewer node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewVerdict {
    pub verdict: VerdictKind,
    pub target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<ReviewFinding>,
    pub reviewer: String,
    pub round: u32,
    pub ts: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spawned_nodes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_action_id: Option<String>,
}

/// Lifecycle of an operator-confirmation action in assisted/escalated orchestration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PendingActionStatus {
    Pending,
    Approved,
    Rejected,
    Cancelled,
}

/// The graph mutation or decision a pending action asks the operator to confirm.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PendingActionKind {
    Spawn {
        task: Box<crate::config::Task>,
        depth: u32,
        review_round: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        held_downstream: Vec<String>,
    },
    SpawnBatch {
        tasks: Vec<crate::config::Task>,
        depth: u32,
        held_downstream: Vec<String>,
    },
    FeedbackIteration {
        reviewer: String,
        target: String,
        round: u32,
        verdict: ReviewVerdict,
        tasks: Vec<crate::config::Task>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        held_downstream: Vec<String>,
    },
    ReviewEscalation {
        reviewer: String,
        target: String,
        round: u32,
        // Serialized as `escalation_reason`: the flattened payload used to collide
        // with the outer `PendingAction::reason`, writing two `reason` keys and
        // making the run unloadable (`duplicate field reason`). The custom
        // `Deserialize` impl on `PendingAction` still reads both legacy keys.
        #[serde(rename = "escalation_reason")]
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verdict: Option<ReviewVerdict>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        proposed_tasks: Vec<crate::config::Task>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        held_downstream: Vec<String>,
    },
    Failover {
        node: String,
        failure: crate::watchdog::FailureInfo,
        attempts: u32,
        same_pair_retry: bool,
        handoffs: u32,
        max_handoffs: u32,
        candidates: Vec<crate::config::FailoverTarget>,
        ask_timeout_secs: u64,
    },
}

/// One operator-confirmation request persisted with the run.
#[derive(Debug, Clone, Serialize)]
pub struct PendingAction {
    pub id: String,
    pub status: PendingActionStatus,
    pub requested_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolution: Option<String>,
    #[serde(flatten)]
    pub payload: PendingActionKind,
}

// Legacy snapshots written before v0.7.x serialized `PendingAction` with a
// flattened payload, so a `review-escalation` entry carried two `reason` keys
// (the outer operator-facing one first, then the escalation cause) and serde
// refused to load the whole run with `duplicate field reason`. The payload key
// is now `escalation_reason`; this implementation keeps reading both shapes:
// two `reason` occurrences map to outer+escalation, a single occurrence on a
// `review-escalation` entry is the escalation cause (the outer reason is
// skipped when absent), and on every other kind it is the outer reason.
impl<'de> Deserialize<'de> for PendingAction {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct PendingActionVisitor;

        impl<'de> serde::de::Visitor<'de> for PendingActionVisitor {
            type Value = PendingAction;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a pending action object")
            }

            fn visit_map<A>(self, mut access: A) -> Result<PendingAction, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut obj = serde_json::Map::new();
                let mut reasons: Vec<serde_json::Value> = Vec::new();
                while let Some(key) = access.next_key::<String>()? {
                    let value: serde_json::Value = access.next_value()?;
                    if key == "reason" {
                        reasons.push(value);
                    } else {
                        obj.insert(key, value);
                    }
                }

                let is_escalation =
                    obj.get("kind").and_then(|k| k.as_str()) == Some("review-escalation");
                let mut outer_reason: Option<serde_json::Value> = None;
                if is_escalation {
                    if obj.contains_key("escalation_reason") {
                        outer_reason = reasons.into_iter().next();
                    } else {
                        if let Some(cause) = reasons.last() {
                            obj.insert("escalation_reason".into(), cause.clone());
                        }
                        if reasons.len() >= 2 {
                            outer_reason = reasons.first().cloned();
                        }
                    }
                } else {
                    outer_reason = reasons.into_iter().next();
                }
                if let Some(reason) = outer_reason {
                    obj.insert("reason".into(), reason);
                }

                #[derive(Deserialize)]
                struct PendingActionFields {
                    id: String,
                    status: PendingActionStatus,
                    requested_by: String,
                    #[serde(default)]
                    reason: Option<String>,
                    created_at: u64,
                    #[serde(default)]
                    resolved_at: Option<u64>,
                    #[serde(default)]
                    resolution: Option<String>,
                }

                let value = serde_json::Value::Object(obj);
                let fields: PendingActionFields =
                    serde_json::from_value(value.clone()).map_err(serde::de::Error::custom)?;
                let payload: PendingActionKind =
                    serde_json::from_value(value).map_err(serde::de::Error::custom)?;
                Ok(PendingAction {
                    id: fields.id,
                    status: fields.status,
                    requested_by: fields.requested_by,
                    reason: fields.reason,
                    created_at: fields.created_at,
                    resolved_at: fields.resolved_at,
                    resolution: fields.resolution,
                    payload,
                })
            }
        }

        deserializer.deserialize_map(PendingActionVisitor)
    }
}

impl PendingAction {
    pub fn is_pending(&self) -> bool {
        self.status == PendingActionStatus::Pending
    }

    pub(crate) fn proposed_tasks(&self) -> &[crate::config::Task] {
        match &self.payload {
            PendingActionKind::Spawn { task, .. } => std::slice::from_ref(task),
            PendingActionKind::SpawnBatch { tasks, .. }
            | PendingActionKind::FeedbackIteration { tasks, .. } => tasks,
            PendingActionKind::ReviewEscalation { proposed_tasks, .. } => proposed_tasks,
            PendingActionKind::Failover { .. } => &[],
        }
    }

    pub fn held_downstream(&self) -> &[String] {
        match &self.payload {
            PendingActionKind::Spawn {
                held_downstream, ..
            }
            | PendingActionKind::SpawnBatch {
                held_downstream, ..
            }
            | PendingActionKind::FeedbackIteration {
                held_downstream, ..
            }
            | PendingActionKind::ReviewEscalation {
                held_downstream, ..
            } => held_downstream,
            PendingActionKind::Failover { .. } => &[],
        }
    }
}

/// Mark every still-pending action with a terminal status. Used by run stop,
/// shutdown, and crash recovery paths. Returns how many actions changed.
pub fn settle_pending_actions(
    state: &mut RunState,
    status: PendingActionStatus,
    resolution: &str,
) -> usize {
    let now = now_secs();
    let mut changed = 0;
    for action in &mut state.pending_actions {
        if action.is_pending() {
            action.status = status;
            action.resolved_at = Some(now);
            action.resolution = Some(resolution.to_string());
            changed += 1;
        }
    }
    changed
}

/// Durable metadata for a node's heavy activity detail. The payloads
/// themselves live in `<run>/tasks/<node>/activity.jsonl`; this compact record
/// is what `state.json`, compact frames, recovery and terminal-run startup need
/// in memory. `synced` is the correctness gate: when false, the in-memory
/// payloads must still be serialized inline because the journal is not known to
/// represent them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeDetailMeta {
    /// Version of this metadata/journal contract. v1 was unframed JSONL; v2
    /// frames each mutation batch and records its committed byte boundary.
    /// Both are additive: snapshots before either simply have no `detail`
    /// field and inline payloads.
    pub schema: u32,
    /// Run-relative append-only JSONL journal path.
    pub journal: PathBuf,
    /// True when every payload mutation through the recorded event count was
    /// appended successfully. False forces inline persistence fallback.
    #[serde(default)]
    pub synced: bool,
    /// Number of journal events successfully appended by zori. It is diagnostic
    /// metadata, not a correctness cursor: replay is idempotent and a repair
    /// snapshot starts with `reset`.
    #[serde(default)]
    pub events: u64,
    /// Byte offset immediately after the last committed batch frame. Readers
    /// must stop at this boundary: later bytes may be a torn write or a newer
    /// mutation published after a metadata snapshot was cloned.
    #[serde(default)]
    pub journal_bytes: u64,
    /// Number of committed batch frames written by this build's journal format.
    /// Legacy v1 journals consist of unframed events and simply have zero here.
    #[serde(default)]
    pub batches: u64,
    #[serde(default)]
    pub turns: usize,
    #[serde(default)]
    pub thoughts: usize,
    #[serde(default)]
    pub tool_calls: usize,
    #[serde(default)]
    pub output_bytes: usize,
    #[serde(default)]
    pub stderr_bytes: usize,
    #[serde(default)]
    pub output_preview: String,
    #[serde(default)]
    pub stderr_preview: String,
    #[serde(default)]
    pub first_turn_preview: String,
    #[serde(default)]
    pub detail_version: u64,
    #[serde(default)]
    pub transcript_version: u64,
    #[serde(default)]
    pub output_version: u64,
    #[serde(default)]
    pub stderr_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_activity_at: Option<u64>,
}

impl NodeDetailMeta {
    fn new(journal: PathBuf) -> Self {
        Self {
            schema: 2,
            journal,
            synced: false,
            events: 0,
            journal_bytes: 0,
            batches: 0,
            turns: 0,
            thoughts: 0,
            tool_calls: 0,
            output_bytes: 0,
            stderr_bytes: 0,
            output_preview: String::new(),
            stderr_preview: String::new(),
            first_turn_preview: String::new(),
            detail_version: 0,
            transcript_version: 0,
            output_version: 0,
            stderr_version: 0,
            detail_activity_at: None,
        }
    }
}

/// Run mode generalizing the historical `is_chat: bool` flag.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunKind {
    #[default]
    Pipeline,
    Chat,
    Crew,
}

impl RunKind {
    pub fn is_pipeline(&self) -> bool {
        *self == Self::Pipeline
    }

    pub fn is_chat(&self) -> bool {
        *self == Self::Chat
    }

    pub fn is_crew(&self) -> bool {
        *self == Self::Crew
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pipeline => "pipeline",
            Self::Chat => "chat",
            Self::Crew => "crew",
        }
    }
}

/// One DAG node: its identity, status, session handle, transcript and result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNode {
    pub id: String,
    pub harness: String,
    pub model: Option<String>,
    /// Short description of this participant's role (Crew).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Whether this participant's harness supports native session resume (Crew).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumable: Option<bool>,
    pub optional: bool,
    /// Effective or task-level permission mode (D15), omitted when unset/bypass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<crate::config::PermissionMode>,
    /// Ids this node waits for — copied from the flow so the UI can draw the
    /// DAG edges straight from a snapshot, without re-reading the YAML.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Provenance: which node initiated creation of this node. Not a DAG edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by: Option<String>,
    /// Formal review target, when this node is a reviewer. Not a DAG edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviews: Option<String>,
    /// Previous iteration this node continues. Not a DAG edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continues: Option<String>,
    /// Spawn depth: zero for boot nodes, parent depth + 1 for spawned nodes.
    #[serde(default, skip_serializing_if = "crate::config::is_zero_u32")]
    pub depth: u32,
    /// One-based iteration number inside a `continues` chain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    /// Monotonic formal-review round (0 for non-reviewers).
    #[serde(default, skip_serializing_if = "crate::config::is_zero_u32")]
    pub review_round: u32,
    /// Structured verdict submitted by this node, if it is a reviewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_verdict: Option<ReviewVerdict>,
    pub status: TaskStatus,
    /// A crash-recovered Stale node has unfinished work. Other stale nodes
    /// previously completed and merely need refreshing after a graph edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovered_at: Option<u64>,
    /// Present once the node has run far enough to record a session.
    pub session: Option<SessionRef>,
    pub turns: Vec<Turn>,
    /// Separate thought/reasoning track streamed by ACP agents (not part of the final answer).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thoughts: Vec<ThoughtEntry>,
    /// Structured tool calls streamed by ACP agents (status, exit code, output).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCallNode>,
    pub output: String,
    pub stderr: String,
    /// Compact journal metadata when this node's detail is offloaded. Old
    /// snapshots do not have it; their inline payloads remain fully valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<NodeDetailMeta>,
    pub exit_code: Option<i32>,
    pub progress: Progress,
    /// Runtime-only epoch incremented when the heavy detail fields are reset.
    /// It is intentionally not persisted: a reload always starts a fresh UI sync.
    #[serde(skip)]
    pub detail_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<u64>,
    pub started_at: Option<u64>,
    pub finished_at: Option<u64>,
    /// The parked question while the node is `Waiting` (the `ASK:` line),
    /// cleared when the answer arrives. Mirrors the last agent turn, but as
    /// a field so the UI/status can show it without re-parsing the
    /// transcript.
    #[serde(default)]
    pub ask: Option<String>,
    #[serde(default)]
    pub questions: Vec<OperatorQuestion>,
    /// The flow this chat node's agent last *proposed* (a ` ```zori-flow `
    /// block), validated server-side. Only ever present on a chat node; the
    /// gate that keeps the model from launching its own graph — the operator's
    /// Run click is the only thing that boots it. `None` = nothing proposed.
    #[serde(default)]
    pub proposal: Option<FlowProposal>,
    /// Present after the compare gate has evaluated a `view: compare` node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare: Option<CompareMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derby: Option<DerbyMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<TaskMetrics>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<AttemptSpan>,
    /// Unix seconds of each watchdog intervention (nudge, retry, extension).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nudges: Vec<u64>,
}

impl TaskNode {
    /// Replace append-oriented detail text, invalidating lazy UI cursors when
    /// the old bytes are not a strict prefix of the replacement. Mutations that
    /// only append keep the epoch stable and can be fetched incrementally.
    pub(crate) fn replace_detail_text(current: &mut String, next: String, epoch: &mut u64) {
        if !next.starts_with(current.as_str()) {
            *epoch = epoch.saturating_add(1);
        }
        *current = next;
    }

    pub(crate) fn replace_stderr(&mut self, next: String) {
        Self::replace_detail_text(&mut self.stderr, next, &mut self.detail_epoch);
    }

    /// A fresh node from a flow task's metadata, in `Pending`.
    pub fn new(
        id: &str,
        harness: &str,
        model: Option<String>,
        optional: bool,
        depends_on: Vec<String>,
    ) -> Self {
        TaskNode {
            id: id.to_string(),
            harness: harness.to_string(),
            model,
            role: None,
            resumable: None,
            optional,
            permission_mode: None,
            depends_on,
            spawned_by: None,
            reviews: None,
            continues: None,
            depth: 0,
            iteration: None,
            review_round: 0,
            review_verdict: None,
            status: TaskStatus::Pending,
            recovered_at: None,
            session: None,
            turns: Vec::new(),
            thoughts: Vec::new(),
            tool_calls: Vec::new(),
            output: String::new(),
            stderr: String::new(),
            detail: None,
            exit_code: None,
            progress: Progress::default(),
            detail_epoch: 0,
            queued_at: None,
            started_at: None,
            finished_at: None,
            ask: None,
            questions: Vec::new(),
            proposal: None,
            compare: None,
            derby: None,
            metrics: None,
            attempts: Vec::new(),
            nudges: Vec::new(),
        }
    }
    pub(crate) fn turns_count(&self) -> usize {
        self.detail
            .as_ref()
            .filter(|meta| meta.synced)
            .map_or(self.turns.len(), |meta| meta.turns)
    }

    pub(crate) fn thoughts_count(&self) -> usize {
        self.detail
            .as_ref()
            .filter(|meta| meta.synced)
            .map_or(self.thoughts.len(), |meta| meta.thoughts)
    }

    pub(crate) fn tool_calls_count(&self) -> usize {
        self.detail
            .as_ref()
            .filter(|meta| meta.synced)
            .map_or(self.tool_calls.len(), |meta| meta.tool_calls)
    }

    pub(crate) fn output_len(&self) -> usize {
        self.detail
            .as_ref()
            .filter(|meta| meta.synced)
            .map_or(self.output.len(), |meta| meta.output_bytes)
    }

    pub(crate) fn stderr_len(&self) -> usize {
        self.detail
            .as_ref()
            .filter(|meta| meta.synced)
            .map_or(self.stderr.len(), |meta| meta.stderr_bytes)
    }

    pub(crate) fn output_preview(&self) -> String {
        self.detail.as_ref().filter(|meta| meta.synced).map_or_else(
            || preview_text(&self.output, 240),
            |meta| meta.output_preview.clone(),
        )
    }

    pub(crate) fn stderr_preview(&self) -> String {
        self.detail.as_ref().filter(|meta| meta.synced).map_or_else(
            || preview_text(&self.stderr, 500),
            |meta| meta.stderr_preview.clone(),
        )
    }

    pub(crate) fn first_turn_preview(&self) -> Option<&str> {
        if let Some(meta) = self.detail.as_ref().filter(|meta| meta.synced) {
            return (!meta.first_turn_preview.is_empty())
                .then_some(meta.first_turn_preview.as_str());
        }
        self.turns.first().map(|turn| turn.text.as_str())
    }

    /// Copy non-scheduling relation metadata from the task specification.
    /// Depth/iteration/review-round are runtime concepts and are set by the
    /// orchestration commit path rather than copied blindly here.
    pub fn apply_task_relations(&mut self, task: &crate::config::Task) {
        self.spawned_by = task.spawned_by.clone();
        self.reviews = task.reviews.clone();
        self.continues = task.continues.clone();
        // A statically declared reviewer is round one of its review chain.
        // Dynamically spawned reviewers may overwrite this with their exact
        // round through NodeRuntimeMeta when the graph mutation is committed.
        if task.reviews.is_some() && self.review_round == 0 {
            self.review_round = 1;
        }
    }

    pub(crate) fn metrics_mut(&mut self) -> &mut TaskMetrics {
        self.metrics.get_or_insert_with(|| TaskMetrics {
            asks: count(self.questions.len()),
            ..Default::default()
        })
    }

    fn fill_metrics(&mut self, now: u64) {
        if self.metrics.is_none() && self.attempts.is_empty() && !self.status.is_terminal() {
            return;
        }
        let secs = self.attempts.first().map_or(0, |span| {
            let end = self
                .finished_at
                .or_else(|| {
                    self.status
                        .is_terminal()
                        .then(|| {
                            self.recovered_at.or_else(|| {
                                self.attempts
                                    .last()
                                    .and_then(|a| a.ended_at.or(a.execution_ended_at))
                            })
                        })
                        .flatten()
                })
                .unwrap_or(now);
            end.saturating_sub(span.started_at)
        });
        let attempts = count(self.attempts.len());
        let verdict = self
            .attempts
            .iter()
            .rev()
            .find_map(|a| a.verdict.clone())
            .or_else(|| {
                self.status
                    .is_terminal()
                    .then(|| self.status.label().into())
            });
        let metrics = self.metrics_mut();
        metrics.secs = secs;
        metrics.attempts = attempts;
        if metrics.verdict.is_none() {
            metrics.verdict = verdict;
        }
    }
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// One lightweight inter-agent (or operator-to-agent) message stored on the run
/// without steering, restarting, or invalidating the recipient node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessage {
    pub id: String,
    pub from: String,
    pub to: String,
    pub body: String,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<u64>,
}

/// The whole run: metadata, the level plan, and a node per task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "RunStateWire")]
pub struct RunState {
    /// Stable id: `<flow>-<timestamp>` (also the `zori-runs/` dir name).
    pub run_id: String,
    pub flow_name: String,
    #[serde(default, skip_serializing_if = "RunKind::is_pipeline")]
    pub kind: RunKind,
    #[serde(default)]
    pub is_chat: bool,
    pub flow_path: PathBuf,
    pub out_dir: Option<PathBuf>,
    pub status: RunStatus,
    /// The DAG level plan (each inner Vec is one level, lexicographically).
    pub levels: Vec<Vec<String>>,
    /// Nodes keyed by id (BTreeMap so JSON order is deterministic).
    pub nodes: BTreeMap<String, TaskNode>,
    /// Orchestration settings captured at boot for provenance and reloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestration: Option<crate::config::Orchestration>,
    /// Operator-confirmation actions created by assisted mode or escalations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_actions: Vec<PendingAction>,
    /// Lightweight inter-agent messages addressed to nodes in this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<AgentMessage>,
    /// Crew-mode state (messages, invocations, artifacts, chains, queues, ask_waits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<crate::crew::model::CrewState>,
    /// Latest cumulative USD cost reported by an ACP session, keyed first by
    /// harness and then by session id. Agents such as OpenCode report a
    /// session total rather than a per-turn amount; keeping the baseline here
    /// lets task metrics add only the delta of each new turn, including after
    /// a process restart or a zori reload.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub acp_session_costs: BTreeMap<String, BTreeMap<String, f64>>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_at: Option<u64>,
    /// Runtime-only publication revision. It is not part of the persisted or
    /// legacy API representation; every mutation increments it under the state lock.
    #[serde(skip)]
    pub rev: u64,
    /// Provenance for the Teams / Pipelines / Research split; `None` on runs
    /// booted before the field existed or from the canvas without a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<RunOrigin>,
}

#[derive(Deserialize)]
struct RunStateWire {
    run_id: String,
    flow_name: String,
    #[serde(default)]
    kind: RunKind,
    #[serde(default)]
    is_chat: bool,
    flow_path: PathBuf,
    out_dir: Option<PathBuf>,
    status: RunStatus,
    levels: Vec<Vec<String>>,
    nodes: BTreeMap<String, TaskNode>,
    #[serde(default)]
    orchestration: Option<crate::config::Orchestration>,
    #[serde(default)]
    pending_actions: Vec<PendingAction>,
    #[serde(default)]
    messages: Vec<AgentMessage>,
    #[serde(default)]
    crew: Option<crate::crew::model::CrewState>,
    #[serde(default)]
    acp_session_costs: BTreeMap<String, BTreeMap<String, f64>>,
    created_at: u64,
    updated_at: u64,
    #[serde(default)]
    activity_at: Option<u64>,
    #[serde(default)]
    origin: Option<RunOrigin>,
}

impl From<RunStateWire> for RunState {
    fn from(raw: RunStateWire) -> Self {
        let mut st = RunState {
            run_id: raw.run_id,
            flow_name: raw.flow_name,
            kind: raw.kind,
            is_chat: raw.is_chat,
            flow_path: raw.flow_path,
            out_dir: raw.out_dir,
            status: raw.status,
            levels: raw.levels,
            nodes: raw.nodes,
            orchestration: raw.orchestration,
            pending_actions: raw.pending_actions,
            messages: raw.messages,
            crew: raw.crew,
            acp_session_costs: raw.acp_session_costs,
            created_at: raw.created_at,
            updated_at: raw.updated_at,
            activity_at: raw.activity_at,
            rev: 0,
            origin: raw.origin,
        };
        st.normalize_kind();
        st
    }
}

/// Where a run came from (Teams / Pipelines / Research split, ADR
/// teams-pipelines-research §1.1). Additive provenance: legacy runs have
/// `None` and are classified by [`RunState::section`]'s fallback rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RunOrigin {
    /// Booted from a saved flow file (team or pipeline template). `path` is
    /// relative to the console's flows root when the file lives inside it,
    /// otherwise the absolute path as given.
    Template { path: String },
    /// A `zori derby --runs` judge run comparing whole pipeline runs.
    Judge {
        runs: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

impl RunOrigin {
    /// Template origin for a boot-from-file path: stored relative to
    /// `flows_root` when the file lives inside it, else as given.
    pub fn template(flows_root: &Path, path: &Path) -> Self {
        let display = match relativize_to_root(flows_root, path) {
            Some(rel) => rel,
            None => path.to_string_lossy().into_owned(),
        };
        Self::Template { path: display }
    }
}

/// `path` relative to `root` when both resolve under it, else `None`.
fn relativize_to_root(root: &Path, path: &Path) -> Option<String> {
    let root_abs = std::path::absolute(root).ok()?;
    let path_abs = std::path::absolute(path).ok()?;
    let rel = path_abs.strip_prefix(&root_abs).ok()?;
    (!rel.as_os_str().is_empty()).then(|| rel.to_string_lossy().into_owned())
}

/// The first-level console section a run belongs to: Teams (crew),
/// Pipelines (pipeline/chat runs) and Research (derby judges, including
/// legacy `run-derby:*` runs booted before `origin` existed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunSection {
    Team,
    Pipeline,
    Research,
}

impl RunSection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Team => "team",
            Self::Pipeline => "pipeline",
            Self::Research => "research",
        }
    }
}

/// One flow task's metadata as passed to [`RunState::new`]:
/// (id, harness, model, optional, depends_on).
pub type TaskMeta = (String, String, Option<String>, bool, Vec<String>);

fn max_opt(activity: &mut u64, ts: Option<u64>) {
    if let Some(ts) = ts {
        *activity = (*activity).max(ts);
    }
}

fn run_id_numeric_suffix(run_id: &str) -> u64 {
    run_id
        .rsplit_once('-')
        .and_then(|(_, tail)| tail.parse::<u64>().ok())
        .unwrap_or(0)
}

impl RunState {
    /// Reconcile `kind` and legacy `is_chat` after deserialization or mutation.
    pub fn normalize_kind(&mut self) {
        if self.kind == RunKind::Pipeline && self.is_chat {
            self.kind = RunKind::Chat;
        }
        match self.kind {
            RunKind::Chat => {
                self.is_chat = true;
            }
            RunKind::Crew => {
                self.is_chat = false;
                self.crew.get_or_insert_with(Default::default);
            }
            RunKind::Pipeline => {}
        }
    }

    fn inferred_activity_at(&self) -> u64 {
        let mut activity = self.created_at;
        for action in &self.pending_actions {
            activity = activity.max(action.created_at);
            max_opt(&mut activity, action.resolved_at);
        }
        for message in &self.messages {
            activity = activity.max(message.created_at);
            max_opt(&mut activity, message.read_at);
        }
        if let Some(crew) = &self.crew {
            for msg in &crew.messages {
                activity = activity.max(msg.created_at);
            }
            for inv in &crew.invocations {
                activity = activity.max(inv.queued_at);
                max_opt(&mut activity, inv.started_at);
                max_opt(&mut activity, inv.ended_at);
            }
        }
        for node in self.nodes.values() {
            if let Some(meta) = &node.detail {
                max_opt(&mut activity, meta.detail_activity_at);
            }
            max_opt(&mut activity, node.recovered_at);
            max_opt(&mut activity, node.queued_at);
            max_opt(&mut activity, node.started_at);
            max_opt(&mut activity, node.finished_at);
            for turn in &node.turns {
                activity = activity.max(turn.ts);
            }
            for thought in &node.thoughts {
                activity = activity.max(thought.ts);
            }
            for call in &node.tool_calls {
                activity = activity.max(call.ts);
            }
            if let Some(proposal) = &node.proposal {
                activity = activity.max(proposal.ts);
                max_opt(&mut activity, proposal.placed_at);
            }
            if let Some(verdict) = &node.review_verdict {
                activity = activity.max(verdict.ts);
            }
            for attempt in &node.attempts {
                activity = activity.max(attempt.started_at);
                max_opt(&mut activity, attempt.ended_at);
                max_opt(&mut activity, attempt.queued_at);
                max_opt(&mut activity, attempt.execution_ended_at);
                max_opt(&mut activity, attempt.waiting_ended_at);
            }
            for nudge in &node.nudges {
                activity = activity.max(*nudge);
            }
        }
        activity
    }

    fn effective_activity_from_evidence(&self, inferred: u64) -> u64 {
        if let Some(activity) = self.activity_at {
            return activity;
        }
        let live = matches!(self.status, RunStatus::Created | RunStatus::Running)
            || self.nodes.values().any(|n| n.status.is_active());
        if live {
            inferred.max(self.updated_at)
        } else {
            inferred
        }
    }

    fn effective_activity_at(&self) -> u64 {
        self.effective_activity_from_evidence(self.inferred_activity_at())
    }

    pub(crate) fn activity_order_key(&self) -> (u64, u64, u64) {
        (
            self.effective_activity_at(),
            self.created_at,
            run_id_numeric_suffix(&self.run_id),
        )
    }

    /// Build the initial state from the flow's tasks and a computed level plan.
    pub fn new(
        run_id: String,
        flow_name: String,
        flow_path: PathBuf,
        out_dir: Option<PathBuf>,
        levels: Vec<Vec<String>>,
        tasks: &[TaskMeta], // (id, harness, model, optional, deps)
    ) -> Self {
        let now = now_secs();
        let mut nodes = BTreeMap::new();
        for (id, harness, model, optional, deps) in tasks {
            nodes.insert(
                id.clone(),
                TaskNode::new(id, harness, model.clone(), *optional, deps.clone()),
            );
        }
        RunState {
            run_id,
            flow_name,
            kind: RunKind::Pipeline,
            is_chat: false,
            flow_path,
            out_dir,
            status: RunStatus::Created,
            levels,
            nodes,
            orchestration: None,
            pending_actions: Vec::new(),
            messages: Vec::new(),
            crew: None,
            acp_session_costs: BTreeMap::new(),
            created_at: now,
            updated_at: now,
            activity_at: Some(now),
            rev: 0,
            origin: None,
        }
    }

    /// The console section this run belongs to (see [`RunSection`]). The
    /// legacy fallback classifies pre-`origin` `run-derby:*` judges as
    /// research so old judge runs do not fall into Pipelines.
    pub fn section(&self) -> RunSection {
        if self.kind.is_crew() {
            return RunSection::Team;
        }
        if matches!(self.origin, Some(RunOrigin::Judge { .. })) {
            return RunSection::Research;
        }
        if self.origin.is_none() && self.flow_name.starts_with("run-derby:") {
            return RunSection::Research;
        }
        RunSection::Pipeline
    }

    /// Recompute the overall run status from node statuses. A run is `Completed`
    /// only when every node is terminal and no *strict* (non-optional) node
    /// failed or was skipped-by-failure. Optional failures are degraded.
    /// A `Waiting` node keeps the run `Running` while it awaits an answer.
    ///
    /// In Crew mode, status reflects live activity (`Running` while any member
    /// is active or dispatchable work is queued; `Completed` once any work has
    /// occurred and the team is idle; `Created` before any work). One failed
    /// invocation never kills the Crew run.
    pub fn recompute_status(&mut self) {
        if self.kind == RunKind::Crew {
            let any_alive = self.nodes.values().any(|n| n.status.is_active())
                || self.pending_actions.iter().any(PendingAction::is_pending)
                || self.crew.as_ref().is_some_and(|c| c.has_live_work());
            if any_alive {
                self.status = RunStatus::Running;
            } else if self
                .crew
                .as_ref()
                .is_some_and(|c| !c.invocations.is_empty() || !c.messages.is_empty())
            {
                self.status = RunStatus::Completed;
            } else {
                self.status = RunStatus::Created;
            }
            return;
        }
        let any_alive = self.nodes.values().any(|n| n.status.is_active());
        if any_alive {
            self.status = RunStatus::Running;
            return;
        }
        if self.pending_actions.iter().any(PendingAction::is_pending) {
            self.status = RunStatus::Running;
            return;
        }
        let all_terminal = self.nodes.values().all(|n| n.status.is_terminal());
        if !all_terminal {
            // Some nodes still pending but none running: created or partially
            // loaded. Leave the status as-is.
            return;
        }
        let hard_failed = self
            .nodes
            .values()
            .any(|n| !n.optional && matches!(n.status, TaskStatus::Failed | TaskStatus::Skipped));
        let hard_stopped = self.nodes.values().any(|n| {
            (!n.optional && n.status == TaskStatus::Stopped)
                || (!n.optional && n.status == TaskStatus::Stale && n.recovered_at.is_some())
        });
        self.status = if hard_failed {
            RunStatus::Failed
        } else if hard_stopped {
            RunStatus::Stopped
        } else {
            RunStatus::Completed
        };
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Execution milestones and diagnostics, emitted once at the source.
pub enum RunEvent<'a> {
    Level(usize, &'a [String]),
    Started(&'a str, &'a str),
    Finished(&'a str, TaskStatus, &'a str),
    Progress(&'a str, u64, usize),
    Notice(&'a str, &'a str),
    Watchdog(&'a str, &'a str),
}

impl fmt::Display for RunEvent<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Level(level, tasks) => write!(f, "── level {level}: {}", tasks.join(", ")),
            Self::Started(id, harness) => write!(f, "  [{id}] started (harness={harness})"),
            Self::Finished(id, status, detail) => write!(f, "  [{id}] {} {detail}", status.label()),
            Self::Progress(id, secs, bytes) => {
                write!(f, "  [{id}] … running {secs}s, {bytes} bytes out so far")
            }
            Self::Notice(id, text) | Self::Watchdog(id, text) => write!(f, "  [{id}] {text}"),
        }
    }
}

type EventHandler = dyn Fn(RunEvent<'_>) + Send + Sync;

/// One lightweight state-publication notice. The heavy state remains behind
/// the emitter lock; consumers coalesce these notices before reading or
/// serializing a representation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateChange {
    pub(crate) rev: u64,
    /// Semantic transitions (status, questions, graph shape, approvals) skip
    /// the UI coalescing window. High-frequency progress/text updates do not.
    pub(crate) urgent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DetailVersions {
    pub(crate) detail: u64,
    pub(crate) transcript: u64,
    pub(crate) output: u64,
    pub(crate) stderr: u64,
}

fn fnv1a(mut h: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// A cheap structural fingerprint for append-oriented detail text. It never
/// scans the whole payload: length plus edge/middle samples catch appends,
/// replacements and resets in practice, while a 26 MiB tool/history buffer can
/// be projected at UI frame rate without another O(size) pass.
fn text_fingerprint(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut h = 0xcbf29ce484222325u64;
    h = fnv1a(h, &bytes.len().to_le_bytes());
    let edge = 64usize.min(bytes.len());
    h = fnv1a(h, &bytes[..edge]);
    if bytes.len() > edge {
        h = fnv1a(h, &bytes[bytes.len() - edge..]);
    }
    if bytes.len() > 192 {
        let mid = bytes.len() / 2;
        let start = mid.saturating_sub(32).min(bytes.len() - 64);
        h = fnv1a(h, &bytes[start..start + 64]);
    }
    h
}

fn mix(h: u64, v: u64) -> u64 {
    let mut x = h ^ v
        .wrapping_add(0x9e3779b97f4a7c15)
        .wrapping_add(h << 6)
        .wrapping_add(h >> 2);
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51afd7ed558ccd);
    x ^ (x >> 33)
}

pub(crate) fn detail_versions(node: &TaskNode) -> DetailVersions {
    if let Some(meta) = node.detail.as_ref().filter(|meta| meta.synced) {
        return DetailVersions {
            detail: meta.detail_version,
            transcript: meta.transcript_version,
            output: meta.output_version,
            stderr: meta.stderr_version,
        };
    }
    raw_detail_versions(node)
}

fn raw_detail_versions(node: &TaskNode) -> DetailVersions {
    let mut transcript = node.turns.len() as u64;
    for turn in &node.turns {
        transcript = mix(transcript, turn.ts);
        transcript = mix(transcript, text_fingerprint(&turn.text));
        transcript = mix(transcript, turn.role as u8 as u64);
    }
    let output = text_fingerprint(&node.output);
    let stderr = text_fingerprint(&node.stderr);
    let mut detail = mix(transcript, output);
    detail = mix(detail, stderr);
    detail = mix(detail, node.detail_epoch);
    // Raw ACP thoughts/tool-call payloads remain available through the legacy
    // full state and artifacts, but no browser panel renders them. They are
    // deliberately outside this detail version: otherwise a high-frequency
    // tool-call append would make the selected node refetch detail it cannot
    // display. Their counts still ride the compact frame as metadata.
    DetailVersions {
        detail,
        transcript,
        output,
        stderr,
    }
}

// --------------------------------------------------------------------------
// Node detail journals
// --------------------------------------------------------------------------
//
// Heavy activity (transcript turns, ACP thoughts/tool calls, captured final
// output and stderr) is append-only run evidence, not scheduling metadata.
// Every mutation goes through `DetailOps` and is first represented as a small
// JSONL event under `tasks/<node>/activity.jsonl`. `state.json` then stores
// only `NodeDetailMeta` plus an empty placeholder payload. If journaling fails
// the node is marked unsynced and the next snapshot keeps the inline payload:
// artifact offload must never trade correctness for size.

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
enum DetailEvent {
    /// Start of one atomically committed mutation batch. `count` excludes the
    /// frame markers themselves. Framing keeps a torn write inside one mutation
    /// from applying only a prefix of that mutation.
    BatchStart {
        id: u64,
        count: u64,
    },
    /// Commit marker for the matching batch. Replay applies buffered events
    /// only when id/count match and every line inside the frame parsed.
    BatchEnd {
        id: u64,
        count: u64,
    },
    Reset,
    Turn {
        index: usize,
        role: Role,
        ts: u64,
        text: String,
    },
    TurnAppend {
        index: usize,
        text: String,
    },
    TurnsClear,
    Thought {
        index: usize,
        ts: u64,
        text: String,
    },
    ThoughtAppend {
        index: usize,
        text: String,
    },
    ThoughtsClear,
    Tool {
        index: usize,
        call: ToolCallNode,
    },
    ToolMeta {
        index: usize,
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    ToolOutputAppend {
        index: usize,
        text: String,
    },
    ToolOutputSet {
        index: usize,
        text: String,
    },
    ToolsClear,
    OutputSet {
        text: String,
    },
    OutputAppend {
        text: String,
    },
    OutputClear,
    StderrSet {
        text: String,
    },
    StderrAppend {
        text: String,
    },
    StderrClear,
}

fn detail_event_op(event: &DetailEvent) -> &'static str {
    match event {
        DetailEvent::BatchStart { .. } => "batch-start",
        DetailEvent::BatchEnd { .. } => "batch-end",
        DetailEvent::Reset => "reset",
        DetailEvent::Turn { .. } => "turn",
        DetailEvent::TurnAppend { .. } => "turn-append",
        DetailEvent::TurnsClear => "turns-clear",
        DetailEvent::Thought { .. } => "thought",
        DetailEvent::ThoughtAppend { .. } => "thought-append",
        DetailEvent::ThoughtsClear => "thoughts-clear",
        DetailEvent::Tool { .. } => "tool",
        DetailEvent::ToolMeta { .. } => "tool-meta",
        DetailEvent::ToolOutputAppend { .. } => "tool-output-append",
        DetailEvent::ToolOutputSet { .. } => "tool-output-set",
        DetailEvent::ToolsClear => "tools-clear",
        DetailEvent::OutputSet { .. } => "output-set",
        DetailEvent::OutputAppend { .. } => "output-append",
        DetailEvent::OutputClear => "output-clear",
        DetailEvent::StderrSet { .. } => "stderr-set",
        DetailEvent::StderrAppend { .. } => "stderr-append",
        DetailEvent::StderrClear => "stderr-clear",
    }
}

/// Append-side performance hint for lazy channel reads. The journal remains
/// the sole correctness authority: every indexed frame and every materialized
/// payload line is re-read and decoded from it, counts/framing must still form
/// an anchored replay, and any index mismatch falls back to the sequential
/// reader. Offsets are absolute byte positions in `activity.jsonl` and lengths
/// include the terminating newline.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct DetailIndexRecord {
    offset: u64,
    len: u64,
    op: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DetailIndexBatch {
    v: u8,
    batch: u64,
    records: Vec<DetailIndexRecord>,
}

/// The replayed heavy detail for one node.
#[derive(Debug, Clone, Default)]
pub(crate) struct NodeDetailSnapshot {
    pub(crate) turns: Vec<Turn>,
    pub(crate) thoughts: Vec<ThoughtEntry>,
    pub(crate) tool_calls: Vec<ToolCallNode>,
    pub(crate) output: String,
    pub(crate) stderr: String,
}

pub(crate) fn detail_journal_rel_path(node_id: &str) -> PathBuf {
    PathBuf::from("tasks")
        .join(crate::artifacts::sanitize_component(node_id))
        .join("activity.jsonl")
}

fn valid_journal_rel_path(path: &Path) -> bool {
    path.is_relative()
        && path.components().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

fn detail_journal_path(run_dir: &Path, node: &TaskNode) -> PathBuf {
    if let Some(meta) = &node.detail {
        if valid_journal_rel_path(&meta.journal) {
            return run_dir.join(&meta.journal);
        }
    }
    run_dir.join(detail_journal_rel_path(&node.id))
}

fn detail_index_path(run_dir: &Path, node: &TaskNode) -> PathBuf {
    let mut rel = if let Some(meta) = &node.detail {
        if valid_journal_rel_path(&meta.journal) {
            meta.journal.clone()
        } else {
            detail_journal_rel_path(&node.id)
        }
    } else {
        detail_journal_rel_path(&node.id)
    };
    rel.set_extension("index");
    run_dir.join(rel)
}

fn upsert_at<T>(items: &mut Vec<T>, index: usize, value: T) {
    if index == items.len() {
        items.push(value);
    } else if let Some(slot) = items.get_mut(index) {
        *slot = value;
    }
}

fn apply_detail_event(detail: &mut NodeDetailSnapshot, event: DetailEvent) {
    match event {
        // Frame markers are interpreted by the streaming replayer itself.
        DetailEvent::BatchStart { .. } | DetailEvent::BatchEnd { .. } => {}
        DetailEvent::Reset => *detail = NodeDetailSnapshot::default(),
        DetailEvent::Turn {
            index,
            role,
            ts,
            text,
        } => upsert_at(&mut detail.turns, index, Turn { role, text, ts }),
        DetailEvent::TurnAppend { index, text } => {
            if let Some(turn) = detail.turns.get_mut(index) {
                turn.text.push_str(&text);
            }
        }
        DetailEvent::TurnsClear => detail.turns.clear(),
        DetailEvent::Thought { index, ts, text } => {
            upsert_at(&mut detail.thoughts, index, ThoughtEntry { text, ts })
        }
        DetailEvent::ThoughtAppend { index, text } => {
            if let Some(thought) = detail.thoughts.get_mut(index) {
                thought.text.push_str(&text);
            }
        }
        DetailEvent::ThoughtsClear => detail.thoughts.clear(),
        DetailEvent::Tool { index, call } => upsert_at(&mut detail.tool_calls, index, call),
        DetailEvent::ToolMeta {
            index,
            id,
            title,
            kind,
            status,
            exit_code,
        } => {
            if let Some(call) = detail.tool_calls.get_mut(index) {
                if call.id == id {
                    if let Some(title) = title {
                        call.title = Some(title);
                    }
                    if let Some(kind) = kind {
                        call.kind = Some(kind);
                    }
                    if let Some(status) = status {
                        call.status = Some(status);
                    }
                    if let Some(exit_code) = exit_code {
                        call.exit_code = Some(exit_code);
                    }
                }
            }
        }
        DetailEvent::ToolOutputAppend { index, text } => {
            if let Some(call) = detail.tool_calls.get_mut(index) {
                call.output.push_str(&text);
            }
        }
        DetailEvent::ToolOutputSet { index, text } => {
            if let Some(call) = detail.tool_calls.get_mut(index) {
                call.output = text;
            }
        }
        DetailEvent::ToolsClear => detail.tool_calls.clear(),
        DetailEvent::OutputSet { text } => detail.output = text,
        DetailEvent::OutputAppend { text } => detail.output.push_str(&text),
        DetailEvent::OutputClear => detail.output.clear(),
        DetailEvent::StderrSet { text } => detail.stderr = text,
        DetailEvent::StderrAppend { text } => detail.stderr.push_str(&text),
        DetailEvent::StderrClear => detail.stderr.clear(),
    }
}

/// The result of replaying as much committed journal content as is readable.
/// Malformed bytes are not silently treated as EOF: later complete frames are
/// still considered, while incomplete batch frames are discarded atomically.
#[derive(Debug, Default)]
pub(crate) struct DetailJournalReplay {
    pub(crate) detail: NodeDetailSnapshot,
    pub(crate) corrupt_lines: usize,
    pub(crate) discarded_batches: usize,
    /// Payload events whose syntax was validated but whose heavy fields were
    /// not materialized because the consumer asked for another channel.
    pub(crate) skipped_channel_events: usize,
    /// Bytes in those skipped events. This is regression evidence that large
    /// excluded channels are streamed past rather than retained whole.
    pub(crate) skipped_channel_bytes: usize,
    /// True when record selection came from the append-side channel index
    /// rather than a sequential compatibility scan.
    pub(crate) indexed: bool,
    /// True when corruption or a missing batch means the replayed value is not
    /// known to descend from the last intact generation. A valid reset snapshot
    /// after the damage clears this flag; until then dependent deltas are not
    /// treated as authoritative.
    pub(crate) unanchored: bool,
}

struct PendingDetailBatch {
    id: u64,
    count: u64,
    seen: u64,
    events: Vec<DetailEvent>,
    corrupt: bool,
}

fn detail_payload_op(op: &str) -> bool {
    matches!(
        op,
        "reset"
            | "turn"
            | "turn-append"
            | "turns-clear"
            | "thought"
            | "thought-append"
            | "thoughts-clear"
            | "tool"
            | "tool-meta"
            | "tool-output-append"
            | "tool-output-set"
            | "tools-clear"
            | "output-set"
            | "output-append"
            | "output-clear"
            | "stderr-set"
            | "stderr-append"
            | "stderr-clear"
    )
}

#[derive(serde::Deserialize)]
struct DetailEventTag<'a> {
    #[serde(borrow)]
    op: &'a str,
}

enum DetailLineRecord {
    Line(Vec<u8>),
    SkippedPayload { bytes: usize },
    Corrupt,
}

fn canonical_detail_op(prefix: &[u8]) -> Option<&str> {
    const MAGIC: &[u8] = br#"{"op":""#;
    let rest = prefix.strip_prefix(MAGIC)?;
    let end = rest.iter().position(|b| *b == b'"')?;
    let op = rest.get(..end)?;
    if op.is_empty() || op.len() > 64 || !op.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    {
        return None;
    }
    std::str::from_utf8(op).ok()
}

fn discard_line_remainder<R: BufRead>(reader: &mut R) -> std::io::Result<usize> {
    let mut bytes = 0usize;
    loop {
        let (take, done) = {
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                return Ok(bytes);
            }
            match buf.iter().position(|b| *b == b'\n') {
                Some(pos) => (pos + 1, true),
                None => (buf.len(), false),
            }
        };
        reader.consume(take);
        bytes = bytes.saturating_add(take);
        if done {
            return Ok(bytes);
        }
    }
}

fn append_line_remainder<R: BufRead>(reader: &mut R, line: &mut Vec<u8>) -> std::io::Result<()> {
    loop {
        let done = {
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                return Ok(());
            }
            match buf.iter().position(|b| *b == b'\n') {
                Some(pos) => {
                    line.extend_from_slice(&buf[..=pos]);
                    reader.consume(pos + 1);
                    true
                }
                None => {
                    line.extend_from_slice(buf);
                    let len = buf.len();
                    reader.consume(len);
                    false
                }
            }
        };
        if done {
            return Ok(());
        }
    }
}

/// Read one logical JSONL record while decoding just enough of its canonical
/// prefix to route channels. Unwanted payload records are discarded in fixed
/// BufRead chunks, so a multi-MiB thought/tool event does not allocate or parse
/// its payload merely to be excluded from a browser detail response.
fn read_detail_record<R: BufRead>(
    reader: &mut R,
    wants: &mut impl FnMut(&str) -> bool,
) -> std::io::Result<Option<DetailLineRecord>> {
    const PREFIX_CAP: usize = 256;
    let mut prefix = Vec::new();
    loop {
        let saw_newline = {
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                return if prefix.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(DetailLineRecord::Line(prefix)))
                };
            }
            let scan = buf.len().min(PREFIX_CAP - prefix.len());
            match buf[..scan].iter().position(|b| *b == b'\n') {
                Some(pos) => {
                    prefix.extend_from_slice(&buf[..=pos]);
                    reader.consume(pos + 1);
                    true
                }
                None => {
                    prefix.extend_from_slice(&buf[..scan]);
                    reader.consume(scan);
                    false
                }
            }
        };
        if saw_newline {
            return Ok(Some(DetailLineRecord::Line(prefix)));
        }
        if prefix.len() < PREFIX_CAP {
            continue;
        }

        let Some(op) = canonical_detail_op(&prefix) else {
            // A valid journal written by zori starts with the internally tagged
            // `op` field in canonical serde order. A huge non-canonical line is
            // treated as corruption (fail-closed) rather than buffered whole.
            discard_line_remainder(reader)?;
            return Ok(Some(DetailLineRecord::Corrupt));
        };
        if detail_payload_op(op) && !wants(op) {
            let rest = discard_line_remainder(reader)?;
            return Ok(Some(DetailLineRecord::SkippedPayload {
                bytes: PREFIX_CAP.saturating_add(rest),
            }));
        }
        if matches!(op, "batch-start" | "batch-end" | "reset") {
            // Valid frame/reset records are small. If one reaches the prefix
            // cap it is structurally corrupt; do not allocate attacker-sized
            // bytes in the name of validation.
            discard_line_remainder(reader)?;
            return Ok(Some(DetailLineRecord::Corrupt));
        }
        append_line_remainder(reader, &mut prefix)?;
        return Ok(Some(DetailLineRecord::Line(prefix)));
    }
}

fn replay_detail_lines_filtered<R: BufRead>(
    mut reader: R,
    mut wants: impl FnMut(&str) -> bool,
) -> std::io::Result<DetailJournalReplay> {
    let mut replay = DetailJournalReplay::default();
    let mut pending: Option<PendingDetailBatch> = None;
    let mut last_batch: Option<u64> = None;
    loop {
        let raw = match read_detail_record(&mut reader, &mut wants)? {
            None => break,
            Some(DetailLineRecord::SkippedPayload { bytes }) => {
                if let Some(batch) = pending.as_mut() {
                    batch.seen = batch.seen.saturating_add(1);
                }
                replay.skipped_channel_events += 1;
                replay.skipped_channel_bytes = replay.skipped_channel_bytes.saturating_add(bytes);
                continue;
            }
            Some(DetailLineRecord::Corrupt) => {
                if let Some(batch) = pending.as_mut() {
                    batch.corrupt = true;
                } else {
                    replay.corrupt_lines += 1;
                    replay.unanchored = true;
                }
                continue;
            }
            Some(DetailLineRecord::Line(raw)) => raw,
        };
        if raw.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let tag = std::str::from_utf8(&raw)
            .ok()
            .and_then(|line| serde_json::from_str::<DetailEventTag<'_>>(line).ok());
        let Some(tag) = tag else {
            if let Some(batch) = pending.as_mut() {
                batch.corrupt = true;
            } else {
                replay.corrupt_lines += 1;
                replay.unanchored = true;
            }
            continue;
        };
        match tag.op {
            "batch-start" | "batch-end" => {
                let parsed = serde_json::from_slice::<DetailEvent>(&raw).ok();
                let Some(event) = parsed else {
                    if let Some(batch) = pending.as_mut() {
                        batch.corrupt = true;
                    } else {
                        replay.corrupt_lines += 1;
                        replay.unanchored = true;
                    }
                    continue;
                };
                match event {
                    DetailEvent::BatchStart { id, count } => {
                        if pending
                            .replace(PendingDetailBatch {
                                id,
                                count,
                                seen: 0,
                                events: Vec::new(),
                                corrupt: false,
                            })
                            .is_some()
                        {
                            // A superseded frame never committed. Even when a later id
                            // happens to line up, dependent deltas are not authoritative
                            // until a reset snapshot re-anchors the journal.
                            replay.discarded_batches += 1;
                            replay.unanchored = true;
                        }
                    }
                    DetailEvent::BatchEnd { id, count } => {
                        if let Some(batch) = pending.take() {
                            if batch.id == id
                                && batch.count == count
                                && batch.seen == count
                                && !batch.corrupt
                            {
                                let starts_reset =
                                    matches!(batch.events.first(), Some(DetailEvent::Reset));
                                let continuous = match last_batch {
                                    None => true,
                                    // A reset is a generation boundary: node-id reuse or
                                    // repair may start a new id sequence after older bytes.
                                    Some(_) if starts_reset => true,
                                    Some(last) => batch.id == last + 1,
                                };
                                if continuous && (!replay.unanchored || starts_reset) {
                                    for event in batch.events {
                                        apply_detail_event(&mut replay.detail, event);
                                    }
                                    if starts_reset {
                                        replay.unanchored = false;
                                    }
                                    last_batch = Some(batch.id);
                                } else {
                                    // A missing/torn batch invalidates dependent deltas.
                                    // Only a later reset snapshot can re-anchor replay.
                                    replay.discarded_batches += 1;
                                    replay.unanchored = true;
                                }
                            } else {
                                replay.discarded_batches += 1;
                                replay.unanchored = true;
                            }
                        } else {
                            // An orphan commit marker is structural corruption. In
                            // particular, payload lines of a batch whose start marker
                            // was torn must never be mistaken for legacy v1 events.
                            replay.corrupt_lines += 1;
                            replay.unanchored = true;
                        }
                    }
                    _ => unreachable!("frame op decoded as payload"),
                }
            }
            op if detail_payload_op(op) => {
                let wanted = wants(op);
                if let Some(batch) = pending.as_mut() {
                    batch.seen = batch.seen.saturating_add(1);
                    if wanted {
                        match serde_json::from_slice::<DetailEvent>(&raw) {
                            Ok(event) => batch.events.push(event),
                            Err(_) => batch.corrupt = true,
                        }
                    } else {
                        replay.skipped_channel_events += 1;
                    }
                } else if wanted {
                    match serde_json::from_slice::<DetailEvent>(&raw) {
                        Ok(event) => {
                            let is_reset = matches!(event, DetailEvent::Reset);
                            if !replay.unanchored || is_reset {
                                apply_detail_event(&mut replay.detail, event);
                                if is_reset {
                                    replay.unanchored = false;
                                }
                            }
                        }
                        Err(_) => {
                            replay.corrupt_lines += 1;
                            replay.unanchored = true;
                        }
                    }
                } else {
                    replay.skipped_channel_events += 1;
                }
            }
            _ => {
                if let Some(batch) = pending.as_mut() {
                    batch.corrupt = true;
                } else {
                    replay.corrupt_lines += 1;
                    replay.unanchored = true;
                }
            }
        }
    }
    if pending.is_some() {
        replay.discarded_batches += 1;
        replay.unanchored = true;
    }
    Ok(replay)
}

fn read_indexed_record(
    file: &mut std::fs::File,
    record: &DetailIndexRecord,
    boundary: u64,
) -> std::io::Result<Option<Vec<u8>>> {
    let Some(end) = record.offset.checked_add(record.len) else {
        return Ok(None);
    };
    if end > boundary || record.len == 0 || record.len > usize::MAX as u64 {
        return Ok(None);
    }
    if matches!(record.op.as_str(), "batch-start" | "batch-end" | "reset") && record.len > 4096 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(record.offset))?;
    let mut raw = Vec::with_capacity(record.len as usize);
    if file.take(record.len).read_to_end(&mut raw)? != record.len as usize {
        return Ok(None);
    }
    Ok(Some(raw))
}

fn indexed_gaps_are_only_separators(
    file: &mut std::fs::File,
    records: &[(u64, DetailIndexRecord)],
    boundary: u64,
) -> std::io::Result<bool> {
    fn whitespace_range(file: &mut std::fs::File, start: u64, len: u64) -> std::io::Result<bool> {
        if len == 0 {
            return Ok(true);
        }
        if len > 4096 {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::with_capacity(len as usize);
        if file.take(len).read_to_end(&mut bytes)? != len as usize {
            return Ok(false);
        }
        Ok(bytes.iter().all(|b| b.is_ascii_whitespace()))
    }

    let Some(first) = records.first() else {
        return Ok(false);
    };
    if !whitespace_range(file, 0, first.1.offset)? {
        return Ok(false);
    }
    for pair in records.windows(2) {
        let Some(end) = pair[0].1.offset.checked_add(pair[0].1.len) else {
            return Ok(false);
        };
        if pair[1].1.offset < end {
            return Ok(false);
        }
        if !whitespace_range(file, end, pair[1].1.offset - end)? {
            return Ok(false);
        }
    }
    let Some(last) = records.last() else {
        return Ok(false);
    };
    Ok(last.1.offset.saturating_add(last.1.len) == boundary)
}

fn indexed_record_has_line_end(
    file: &mut std::fs::File,
    record: &DetailIndexRecord,
    boundary: u64,
) -> std::io::Result<bool> {
    let Some(end) = record.offset.checked_add(record.len) else {
        return Ok(false);
    };
    if end > boundary || record.len < 2 {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(end - 1))?;
    let mut newline = [0u8; 1];
    file.read_exact(&mut newline)?;
    Ok(newline[0] == b'\n')
}

fn indexed_record_channel_matches(
    file: &mut std::fs::File,
    record: &DetailIndexRecord,
    boundary: u64,
) -> std::io::Result<bool> {
    let Some(end) = record.offset.checked_add(record.len) else {
        return Ok(false);
    };
    if end > boundary || record.len < 2 {
        return Ok(false);
    }
    let prefix_len = record.len.min(96);
    file.seek(SeekFrom::Start(record.offset))?;
    let mut prefix = Vec::with_capacity(prefix_len as usize);
    if file.take(prefix_len).read_to_end(&mut prefix)? != prefix_len as usize {
        return Ok(false);
    }
    if canonical_detail_op(&prefix) != Some(record.op.as_str()) {
        return Ok(false);
    }
    Ok(true)
}

/// Replay through the append-side channel index. Every frame and every line
/// the caller will materialize is still read from the authoritative journal;
/// only excluded payload bytes are never read. Any inconsistency returns
/// `None`, letting the caller fall back to the sequential compatibility path.
fn replay_detail_journal_indexed(
    journal_path: &Path,
    index_path: &Path,
    boundary: u64,
    mut wants: impl FnMut(&str) -> bool,
) -> std::io::Result<Option<DetailJournalReplay>> {
    let Ok(index_file) = std::fs::File::open(index_path) else {
        return Ok(None);
    };
    let mut journal = std::fs::File::open(journal_path)?;
    let mut records = Vec::new();
    for line in std::io::BufReader::new(index_file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(batch) = serde_json::from_str::<DetailIndexBatch>(&line) else {
            return Ok(None);
        };
        if batch.v != 1 {
            return Ok(None);
        }
        // An index line must describe one whole framed mutation. In
        // particular it may not omit the commit frames and trick legacy
        // compatibility into applying the payload events as unframed lines.
        let well_formed = batch.records.len() >= 2
            && batch.records.first().is_some_and(|r| r.op == "batch-start")
            && batch.records.last().is_some_and(|r| r.op == "batch-end")
            && batch.records[1..batch.records.len() - 1]
                .iter()
                .all(|r| !matches!(r.op.as_str(), "batch-start" | "batch-end"));
        if !well_formed {
            return Ok(None);
        }
        records.extend(
            batch
                .records
                .into_iter()
                .map(|record| (batch.batch, record)),
        );
    }
    if records.is_empty() {
        return Ok(None);
    }
    let mut previous_end = 0u64;
    for (_, record) in &records {
        let Some(end) = record.offset.checked_add(record.len) else {
            return Ok(None);
        };
        if record.offset < previous_end || end > boundary {
            return Ok(None);
        }
        previous_end = end;
    }
    if !indexed_gaps_are_only_separators(&mut journal, &records, boundary)? {
        return Ok(None);
    }

    let mut replay = DetailJournalReplay::default();
    let mut pending: Option<PendingDetailBatch> = None;
    let mut last_batch: Option<u64> = None;
    for (indexed_batch, record) in records {
        // Record lengths are part of the journal's line structure, not just
        // lookup hints. Overwriting a terminator must fall back to sequential
        // parsing rather than letting two physical lines be reinterpreted.
        if !indexed_record_has_line_end(&mut journal, &record, boundary)? {
            return Ok(None);
        }
        let op = record.op.as_str();
        let is_frame = matches!(op, "batch-start" | "batch-end");
        let wanted = detail_payload_op(op) && wants(op);
        if !is_frame && !wanted {
            if detail_payload_op(op) {
                // The sidecar is not trusted to classify channels. Read only the
                // small canonical header and terminating newline of an excluded
                // line; its multi-megabyte payload bytes remain unread.
                if !indexed_record_channel_matches(&mut journal, &record, boundary)? {
                    return Ok(None);
                }
                if let Some(batch) = pending.as_mut() {
                    batch.seen = batch.seen.saturating_add(1);
                }
                replay.skipped_channel_events += 1;
                replay.skipped_channel_bytes = replay
                    .skipped_channel_bytes
                    .saturating_add(record.len as usize);
            } else {
                return Ok(None);
            }
            continue;
        }
        let Some(raw) = read_indexed_record(&mut journal, &record, boundary)? else {
            return Ok(None);
        };
        let tag = std::str::from_utf8(&raw)
            .ok()
            .and_then(|line| serde_json::from_str::<DetailEventTag<'_>>(line).ok());
        if tag.is_none_or(|tag| tag.op != op) {
            return Ok(None);
        }
        let Ok(event) = serde_json::from_slice::<DetailEvent>(&raw) else {
            return Ok(None);
        };
        if is_frame {
            match event {
                DetailEvent::BatchStart { id, count } => {
                    if id != indexed_batch {
                        return Ok(None);
                    }
                    if pending
                        .replace(PendingDetailBatch {
                            id,
                            count,
                            seen: 0,
                            events: Vec::new(),
                            corrupt: false,
                        })
                        .is_some()
                    {
                        replay.discarded_batches += 1;
                        replay.unanchored = true;
                    }
                }
                DetailEvent::BatchEnd { id, count } => {
                    if id != indexed_batch {
                        return Ok(None);
                    }
                    if let Some(batch) = pending.take() {
                        if batch.id == id
                            && batch.count == count
                            && batch.seen == count
                            && !batch.corrupt
                        {
                            let starts_reset =
                                matches!(batch.events.first(), Some(DetailEvent::Reset));
                            let continuous = match last_batch {
                                None => true,
                                Some(_) if starts_reset => true,
                                Some(last) => batch.id == last + 1,
                            };
                            if continuous && (!replay.unanchored || starts_reset) {
                                for event in batch.events {
                                    apply_detail_event(&mut replay.detail, event);
                                }
                                if starts_reset {
                                    replay.unanchored = false;
                                }
                                last_batch = Some(batch.id);
                            } else {
                                replay.discarded_batches += 1;
                                replay.unanchored = true;
                            }
                        } else {
                            replay.discarded_batches += 1;
                            replay.unanchored = true;
                        }
                    } else {
                        replay.corrupt_lines += 1;
                        replay.unanchored = true;
                    }
                }
                _ => return Ok(None),
            }
            continue;
        }

        if let Some(batch) = pending.as_mut() {
            batch.seen = batch.seen.saturating_add(1);
            batch.events.push(event);
        } else {
            let is_reset = matches!(event, DetailEvent::Reset);
            if !replay.unanchored || is_reset {
                apply_detail_event(&mut replay.detail, event);
                if is_reset {
                    replay.unanchored = false;
                }
            }
        }
    }
    if pending.is_some() {
        replay.discarded_batches += 1;
        replay.unanchored = true;
    }
    if replay.unanchored || replay.corrupt_lines > 0 || replay.discarded_batches > 0 {
        return Ok(None);
    }
    replay.indexed = true;
    Ok(Some(replay))
}

fn replay_detail_lines<R: BufRead>(reader: R) -> std::io::Result<DetailJournalReplay> {
    replay_detail_lines_filtered(reader, |_| true)
}

/// Channels a lazy consumer actually materializes. Raw ACP thoughts/tool calls
/// are large and absent from the browser detail response, so endpoint-specific
/// replay can avoid retaining them while still validating batch framing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DetailChannels {
    pub(crate) turns: bool,
    pub(crate) thoughts: bool,
    pub(crate) tool_calls: bool,
    pub(crate) output: bool,
    pub(crate) stderr: bool,
}

impl DetailChannels {
    fn selects_all(&self) -> bool {
        self.turns && self.thoughts && self.tool_calls && self.output && self.stderr
    }

    pub(crate) const ALL: Self = Self {
        turns: true,
        thoughts: true,
        tool_calls: true,
        output: true,
        stderr: true,
    };

    pub(crate) const UI_DETAIL: Self = Self {
        turns: true,
        thoughts: false,
        tool_calls: false,
        output: true,
        stderr: true,
    };

    pub(crate) const OUTPUT_ONLY: Self = Self {
        turns: false,
        thoughts: false,
        tool_calls: false,
        output: true,
        stderr: false,
    };

    fn wants_op(&self, op: &str) -> bool {
        match op {
            "turn" | "turn-append" | "turns-clear" => self.turns,
            "thought" | "thought-append" | "thoughts-clear" => self.thoughts,
            "tool" | "tool-meta" | "tool-output-append" | "tool-output-set" | "tools-clear" => {
                self.tool_calls
            }
            "output-set" | "output-append" | "output-clear" => self.output,
            "stderr-set" | "stderr-append" | "stderr-clear" => self.stderr,
            "reset" => true,
            _ => false,
        }
    }
}

fn detail_journal_read_limit(file: &std::fs::File, node: &TaskNode) -> std::io::Result<u64> {
    let len = file.metadata()?.len();
    let Some(boundary) = node
        .detail
        .as_ref()
        .filter(|meta| meta.journal_bytes > 0)
        .map(|meta| meta.journal_bytes)
    else {
        // Legacy v1 snapshots predate the boundary field and are read to EOF
        // as a compatibility fallback.
        return Ok(len);
    };
    if len < boundary {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("journal is shorter than its committed boundary: {len} < {boundary} bytes"),
        ));
    }
    Ok(boundary)
}

/// Replay one node's journal up to the byte boundary published in its metadata.
/// Later bytes may be a torn write or a mutation newer than the cloned metadata;
/// neither may leak into a projection made for the older revision. Legacy v1
/// snapshots predate the boundary field and are read to EOF as a compatibility
/// fallback.
fn require_anchored_replay(replay: DetailJournalReplay) -> std::io::Result<NodeDetailSnapshot> {
    if replay.unanchored {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "journal has {} corrupt line(s) and {} discarded batch(es) without a later reset",
                replay.corrupt_lines, replay.discarded_batches
            ),
        ));
    }
    Ok(replay.detail)
}

pub(crate) fn read_detail_journal_replay(
    run_dir: &Path,
    node: &TaskNode,
) -> std::io::Result<DetailJournalReplay> {
    let path = detail_journal_path(run_dir, node);
    let file = std::fs::File::open(&path)?;
    let limit = detail_journal_read_limit(&file, node)?;
    replay_detail_lines(std::io::BufReader::new(file.take(limit)))
}

/// Validate that the committed journal still replays to the exact payload
/// captured before the current mutation. A dependent delta is meaningful only
/// against that pre-image; any truncation, in-place corruption, torn frame or
/// semantically divergent valid JSON forces the mutation to publish a repair
/// snapshot instead of a dependent batch.
fn committed_journal_matches(
    run_dir: &Path,
    node: &TaskNode,
    expected: [u8; 32],
) -> std::io::Result<bool> {
    // Replaying through the committed boundary validates framing, continuity,
    // truncation, in-place corruption, and semantic content in one pass. A
    // short file is never repairable from the committed journal itself, so it
    // is a hard validation error even when memory currently holds a full copy.
    match read_detail_journal_replay(run_dir, node) {
        Ok(replay) => Ok(!replay.unanchored && detail_snapshot_audit(&replay.detail) == expected),
        // Structural corruption is reported in the replay itself. Any I/O
        // error means the committed pre-image could not be audited at all, so
        // a dependent write must fail closed rather than re-anchor history
        // from whichever bytes happen to remain in memory.
        Err(e) => Err(e),
    }
}
fn committed_detail_invalid(
    run_dir: Option<&Path>,
    node: &TaskNode,
    repair: bool,
    first_generation: bool,
) -> std::io::Result<bool> {
    if repair || first_generation || node.detail.is_none() {
        return Ok(false);
    }
    let Some(run_dir) = run_dir else {
        return Ok(false);
    };
    committed_journal_matches(run_dir, node, detail_payload_audit(node)).map(|valid| !valid)
}

/// Replay one node's journal. Unframed legacy events apply line by line;
/// framed batches apply only when their commit marker and count are intact.
#[cfg(test)]
pub(crate) fn read_detail_journal(
    run_dir: &Path,
    node: &TaskNode,
) -> std::io::Result<NodeDetailSnapshot> {
    Ok(read_detail_journal_replay(run_dir, node)?.detail)
}

pub(crate) fn read_detail_journal_channels(
    run_dir: &Path,
    node: &TaskNode,
    channels: DetailChannels,
) -> std::io::Result<NodeDetailSnapshot> {
    let path = detail_journal_path(run_dir, node);
    let file = std::fs::File::open(&path)?;
    let limit = detail_journal_read_limit(&file, node)?;
    let indexed = (!channels.selects_all()).then(|| {
        replay_detail_journal_indexed(&path, &detail_index_path(run_dir, node), limit, |op| {
            channels.wants_op(op)
        })
    });
    if let Some(result) = indexed {
        if let Some(replay) = result? {
            return require_anchored_replay(replay);
        }
    }
    require_anchored_replay(replay_detail_lines_filtered(
        std::io::BufReader::new(file.take(limit)),
        |op| channels.wants_op(op),
    )?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DetailJournalFingerprint {
    len: u64,
    modified: (i64, i64),
    inode: u64,
    change: (i64, i64),
    sample: [u8; 32],
}

fn detail_journal_sample(path: &Path, len: u64) -> std::io::Result<[u8; 32]> {
    use sha2::Digest;
    const WINDOW: u64 = 4096;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    hasher.update(len.to_le_bytes());
    let mut positions = vec![0, len / 2, len.saturating_sub(WINDOW)];
    positions.sort_unstable();
    positions.dedup();
    for position in positions {
        file.seek(SeekFrom::Start(position))?;
        let mut remaining = WINDOW.min(len.saturating_sub(position));
        let mut offset = position;
        let mut buf = [0u8; 4096];
        while remaining > 0 {
            let wanted = remaining.min(buf.len() as u64) as usize;
            let read = file.read(&mut buf[..wanted])?;
            if read == 0 {
                break;
            }
            hasher.update(offset.to_le_bytes());
            hasher.update(&buf[..read]);
            offset = offset.saturating_add(read as u64);
            remaining = remaining.saturating_sub(read as u64);
        }
    }
    Ok(hasher.finalize().into())
}

fn detail_journal_fingerprint(path: &Path) -> std::io::Result<DetailJournalFingerprint> {
    let meta = std::fs::metadata(path)?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| (duration.as_secs() as i64, duration.subsec_nanos() as i64))
        .unwrap_or((0, 0));
    let sample = detail_journal_sample(path, meta.len())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(DetailJournalFingerprint {
            len: meta.len(),
            modified,
            inode: meta.ino(),
            change: (meta.ctime(), meta.ctime_nsec()),
            sample,
        })
    }
    #[cfg(not(unix))]
    {
        Ok(DetailJournalFingerprint {
            len: meta.len(),
            modified,
            inode: 0,
            change: (0, 0),
            sample,
        })
    }
}

/// Last journal prefix this emitter either fully replayed or wrote itself.
/// This makes steady-state streaming validation incremental instead of
/// replaying the whole committed prefix for every chunk. An ordinary external
/// append, replace or truncation changes the fingerprint and forces the
/// next mutation back through full replay validation. Bounded head/middle/tail
/// sampling also catches ordinary same-length edits near those windows without
/// reintroducing linear IO. An edit elsewhere that also preserves timestamps is
/// outside this non-adversarial integrity cache; readers still diagnose
/// corruption when they replay the journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DetailJournalTrust {
    fingerprint: DetailJournalFingerprint,
    journal_bytes: u64,
    batches: u64,
}

#[derive(Debug, Clone, Copy)]
struct DetailAppend {
    events: u64,
    end_offset: u64,
    batch: u64,
}

fn encode_indexed_detail_line(
    encoded: &mut Vec<u8>,
    records: &mut Vec<DetailIndexRecord>,
    start_offset: u64,
    event: &DetailEvent,
) -> std::io::Result<()> {
    let offset = start_offset.saturating_add(encoded.len() as u64);
    serde_json::to_writer(&mut *encoded, event).map_err(std::io::Error::other)?;
    encoded.push(b'\n');
    let end = start_offset.saturating_add(encoded.len() as u64);
    records.push(DetailIndexRecord {
        offset,
        len: end.saturating_sub(offset),
        op: detail_event_op(event).to_owned(),
    });
    Ok(())
}

fn append_detail_events(
    run_dir: &Path,
    node: &TaskNode,
    events: &[DetailEvent],
    batch: u64,
) -> std::io::Result<DetailAppend> {
    if events.is_empty() {
        let path = detail_journal_path(run_dir, node);
        let end_offset = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        return Ok(DetailAppend {
            events: 0,
            end_offset,
            batch: batch.saturating_sub(1),
        });
    }
    let path = detail_journal_path(run_dir, node);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let existed = std::fs::symlink_metadata(&path).is_ok();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    let start_offset = file.metadata()?.len();
    let count = events.len() as u64;
    let mut encoded = Vec::new();
    let mut records = Vec::with_capacity(events.len() + 2);
    // Always start at a fresh line. If the previous write was torn before its
    // newline, this separator closes that unreadable fragment instead of
    // concatenating the next batch header onto it. The separator itself is not
    // an indexed event record.
    encoded.push(b'\n');
    encode_indexed_detail_line(
        &mut encoded,
        &mut records,
        start_offset,
        &DetailEvent::BatchStart { id: batch, count },
    )?;
    for event in events {
        encode_indexed_detail_line(&mut encoded, &mut records, start_offset, event)?;
    }
    encode_indexed_detail_line(
        &mut encoded,
        &mut records,
        start_offset,
        &DetailEvent::BatchEnd { id: batch, count },
    )?;
    file.write_all(&encoded)?;
    file.flush()?;
    file.sync_data()?;
    #[cfg(unix)]
    if !existed {
        // `sync_data` orders the file's contents, but not necessarily the
        // directory entry that first named it. A journal boundary is allowed
        // to be old; it must never point at a file creation a power loss can
        // still roll back.
        if let Some(parent) = path.parent() {
            std::fs::File::open(parent)?.sync_all()?;
        }
    }

    // The sidecar index is a performance hint, not a second correctness
    // authority. It is therefore best-effort: a missing/torn/mismatched index
    // merely falls back to the sequential reader, while an intact one lets a
    // lazy terminal-detail response skip multi-megabyte excluded channels.
    let index = DetailIndexBatch {
        v: 1,
        batch,
        records,
    };
    match serde_json::to_vec(&index) {
        Ok(mut line) => {
            line.push(b'\n');
            let index_path = detail_index_path(run_dir, node);
            let write = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&index_path)
                .and_then(|mut index_file| {
                    index_file.write_all(&line)?;
                    index_file.flush()
                });
            if let Err(e) = write {
                eprintln!(
                    "warning: appending detail channel index for '{}': {e}",
                    node.id
                );
            }
        }
        Err(e) => {
            eprintln!(
                "warning: encoding detail channel index for '{}': {e}",
                node.id
            );
        }
    }

    let end_offset = file.metadata()?.len();
    Ok(DetailAppend {
        events: count,
        end_offset,
        batch,
    })
}

/// A detail mutation was not applied because the authoritative journal-backed
/// payload could not be read. This is deliberately distinct from an append
/// failure: append failure falls back to inline persistence after a complete
/// in-memory mutation, while a hydration/read failure means the mutation input
/// itself was incomplete and must be retried unchanged.
#[derive(Debug)]
pub enum DetailMutationError {
    Hydrate(std::io::Error),
    Validate(std::io::Error),
}

impl fmt::Display for DetailMutationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hydrate(e) => write!(f, "reading detail journal: {e}"),
            Self::Validate(e) => write!(f, "validating committed detail journal: {e}"),
        }
    }
}

impl std::error::Error for DetailMutationError {}

fn audit_text(hasher: &mut sha2::Sha256, text: &str) {
    use sha2::Digest;
    hasher.update((text.len() as u64).to_le_bytes());
    hasher.update(text.as_bytes());
}

fn audit_opt_text(hasher: &mut sha2::Sha256, text: &Option<String>) {
    use sha2::Digest;
    match text {
        Some(text) => {
            hasher.update([1]);
            audit_text(hasher, text);
        }
        None => hasher.update([0]),
    }
}

fn audit_detail_fields(
    turns: &[Turn],
    thoughts: &[ThoughtEntry],
    tool_calls: &[ToolCallNode],
    output: &str,
    stderr: &str,
) -> [u8; 32] {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"zori-detail-v1\0");
    hasher.update((turns.len() as u64).to_le_bytes());
    for turn in turns {
        hasher.update((turn.role as u8).to_le_bytes());
        hasher.update(turn.ts.to_le_bytes());
        audit_text(&mut hasher, &turn.text);
    }
    hasher.update(b"thoughts\0");
    hasher.update((thoughts.len() as u64).to_le_bytes());
    for thought in thoughts {
        hasher.update(thought.ts.to_le_bytes());
        audit_text(&mut hasher, &thought.text);
    }
    hasher.update(b"tool-calls\0");
    hasher.update((tool_calls.len() as u64).to_le_bytes());
    for call in tool_calls {
        audit_text(&mut hasher, &call.id);
        audit_opt_text(&mut hasher, &call.title);
        audit_opt_text(&mut hasher, &call.kind);
        audit_opt_text(&mut hasher, &call.status);
        hasher.update(
            call.exit_code
                .map(|v| v as i64 as u64)
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        hasher.update(call.ts.to_le_bytes());
        audit_text(&mut hasher, &call.output);
    }
    hasher.update(b"output\0");
    audit_text(&mut hasher, output);
    hasher.update(b"stderr\0");
    audit_text(&mut hasher, stderr);
    hasher.finalize().into()
}

/// Full-content digest used only to detect writes that bypass DetailOps. The
/// compact UI versions deliberately remain sampled/cheap; this audit is the
/// correctness boundary and is not exposed to clients.
fn detail_payload_audit(node: &TaskNode) -> [u8; 32] {
    audit_detail_fields(
        &node.turns,
        &node.thoughts,
        &node.tool_calls,
        &node.output,
        &node.stderr,
    )
}

fn detail_snapshot_audit(detail: &NodeDetailSnapshot) -> [u8; 32] {
    audit_detail_fields(
        &detail.turns,
        &detail.thoughts,
        &detail.tool_calls,
        &detail.output,
        &detail.stderr,
    )
}

#[derive(Clone, Copy)]
struct DetailAuditBaseline {
    digest: [u8; 32],
    offloaded: bool,
}

fn detail_audit_baselines(state: &RunState) -> BTreeMap<String, DetailAuditBaseline> {
    state
        .nodes
        .iter()
        .filter(|(_, node)| node.detail.as_ref().is_some_and(|meta| meta.synced))
        .map(|(id, node)| {
            (
                id.clone(),
                DetailAuditBaseline {
                    digest: detail_payload_audit(node),
                    offloaded: detail_is_offloaded(node),
                },
            )
        })
        .collect()
}

/// Re-anchor a direct edit made against an offloaded compact shell. The shell
/// intentionally contains no sibling bytes, so the post-mutation value alone
/// cannot distinguish "editor replaced output" from "all other channels are
/// empty". Non-empty post-mutation channels are the editor's overlay; every
/// channel left empty is restored from the journaled pre-image. If that
/// journal cannot be replayed, keep the exact edited shell rather than
/// inventing data.
fn merge_offloaded_direct_edit(run_dir: &Path, node: &mut TaskNode) {
    let overlay = take_detail_payload(node);
    let Ok(replay) = read_detail_journal_replay(run_dir, node) else {
        restore_detail_payload(node, overlay);
        return;
    };
    if replay.unanchored {
        restore_detail_payload(node, overlay);
        return;
    }
    let mut detail = replay.detail;
    if !overlay.turns.is_empty() {
        detail.turns = overlay.turns;
    }
    if !overlay.thoughts.is_empty() {
        detail.thoughts = overlay.thoughts;
    }
    if !overlay.tool_calls.is_empty() {
        detail.tool_calls = overlay.tool_calls;
    }
    if !overlay.output.is_empty() {
        detail.output = overlay.output;
    }
    if !overlay.stderr.is_empty() {
        detail.stderr = overlay.stderr;
    }
    restore_detail_payload(node, detail);
}

fn journal_last_batch(run_dir: &Path, node: &TaskNode) -> u64 {
    let path = detail_journal_path(run_dir, node);
    let Ok(mut file) = std::fs::File::open(&path) else {
        return 0;
    };
    let Ok(len) = file.metadata().map(|meta| meta.len()) else {
        return 0;
    };
    let boundary = node
        .detail
        .as_ref()
        .filter(|meta| meta.journal_bytes > 0)
        .map_or(len, |meta| meta.journal_bytes.min(len));
    if boundary == 0 {
        return 0;
    }
    const TAIL: u64 = 8192;
    let start = boundary.saturating_sub(TAIL);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return 0;
    }
    let mut bytes = Vec::new();
    if file.take(boundary - start).read_to_end(&mut bytes).is_err() {
        return 0;
    }
    let mut last = 0;
    for line in bytes.split(|byte| *byte == b'\n') {
        let Ok(text) = std::str::from_utf8(line) else {
            continue;
        };
        if let Ok(DetailEvent::BatchEnd { id, .. }) = serde_json::from_str::<DetailEvent>(text) {
            last = last.max(id);
        }
    }
    last
}

fn next_detail_batch(run_dir: &Path, node: &TaskNode) -> u64 {
    let recorded = node.detail.as_ref().map_or(0, |meta| meta.batches);
    recorded.max(journal_last_batch(run_dir, node)) + 1
}

fn detail_journal_tail_diverged(run_dir: &Path, node: &TaskNode) -> bool {
    let Some(meta) = node.detail.as_ref().filter(|meta| meta.synced) else {
        return false;
    };
    if meta.journal_bytes == 0 {
        // Pre-boundary journals are a compatibility case; replay reads them to
        // EOF and the next successful append republishes an exact boundary.
        return false;
    }
    match std::fs::metadata(detail_journal_path(run_dir, node)) {
        // Extra bytes may be a torn tail and are superseded by a repair reset.
        // A short file is not merely tail divergence: it means the committed
        // prefix itself is gone, so validation/hydration must hard-fail rather
        // than overwriting that fact with a reset derived from whatever memory
        // happens to remain.
        Ok(file) => file.len() > meta.journal_bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

fn detail_activity_at(node: &TaskNode) -> Option<u64> {
    let mut latest = None;
    let mut add = |ts: u64| {
        latest = Some(latest.map_or(ts, |old: u64| old.max(ts)));
    };
    for turn in &node.turns {
        add(turn.ts);
    }
    for thought in &node.thoughts {
        add(thought.ts);
    }
    for call in &node.tool_calls {
        add(call.ts);
    }
    latest
}

fn refresh_detail_meta(node: &mut TaskNode, synced: bool, append: Option<DetailAppend>) {
    let versions = raw_detail_versions(node);
    let journal = node
        .detail
        .as_ref()
        .map(|meta| meta.journal.clone())
        .unwrap_or_else(|| detail_journal_rel_path(&node.id));
    let output_preview = preview_text(&node.output, 240);
    let stderr_preview = preview_text(&node.stderr, 500);
    let first_turn_preview = node
        .turns
        .first()
        .map(|turn| preview_text(&turn.text, 96))
        .unwrap_or_default();
    let activity = detail_activity_at(node);
    let turns = node.turns.len();
    let thoughts = node.thoughts.len();
    let tool_calls = node.tool_calls.len();
    let output_bytes = node.output.len();
    let stderr_bytes = node.stderr.len();
    let meta = node
        .detail
        .get_or_insert_with(|| NodeDetailMeta::new(journal));
    meta.schema = 2;
    meta.synced = synced;
    if synced {
        if let Some(append) = append {
            meta.events = meta.events.saturating_add(append.events);
            meta.journal_bytes = append.end_offset;
            meta.batches = meta.batches.max(append.batch);
        }
    }
    meta.turns = turns;
    meta.thoughts = thoughts;
    meta.tool_calls = tool_calls;
    meta.output_bytes = output_bytes;
    meta.stderr_bytes = stderr_bytes;
    meta.output_preview = output_preview;
    meta.stderr_preview = stderr_preview;
    meta.first_turn_preview = first_turn_preview;
    meta.detail_version = versions.detail;
    meta.transcript_version = versions.transcript;
    meta.output_version = versions.output;
    meta.stderr_version = versions.stderr;
    meta.detail_activity_at = activity;
}

fn has_detail_payload(node: &TaskNode) -> bool {
    !node.turns.is_empty()
        || !node.thoughts.is_empty()
        || !node.tool_calls.is_empty()
        || !node.output.is_empty()
        || !node.stderr.is_empty()
}

fn clear_detail_payload(node: &mut TaskNode) {
    // Rebind rather than clear: eviction is the memory bound, so the backing
    // allocations themselves must be dropped instead of retaining capacity.
    node.turns = Vec::new();
    node.thoughts = Vec::new();
    node.tool_calls = Vec::new();
    node.output = String::new();
    node.stderr = String::new();
}

pub(crate) fn detail_is_offloaded(node: &TaskNode) -> bool {
    let Some(meta) = node.detail.as_ref().filter(|meta| meta.synced) else {
        return false;
    };
    let recorded = meta.turns > 0
        || meta.thoughts > 0
        || meta.tool_calls > 0
        || meta.output_bytes > 0
        || meta.stderr_bytes > 0;
    recorded
        && node.turns.is_empty()
        && node.thoughts.is_empty()
        && node.tool_calls.is_empty()
        && node.output.is_empty()
        && node.stderr.is_empty()
}

/// Whether the compact metadata still describes the payload currently inline.
/// Detail mutations are supposed to go through `DetailOps`; this check is the
/// safety net for recovery code or a future callsite that edits the legacy
/// fields directly. Such a write must degrade to inline persistence, never be
/// silently dropped because a stale journal happens to exist.
fn detail_meta_matches_payload(node: &TaskNode) -> bool {
    let Some(meta) = node.detail.as_ref().filter(|meta| meta.synced) else {
        return false;
    };
    if detail_is_offloaded(node) {
        return true;
    }
    let versions = raw_detail_versions(node);
    // The composite detail version also mixes the runtime-only reset epoch;
    // after a reload that epoch intentionally starts at zero. The three
    // payload versions are the durable content check here.
    meta.turns == node.turns.len()
        && meta.thoughts == node.thoughts.len()
        && meta.tool_calls == node.tool_calls.len()
        && meta.output_bytes == node.output.len()
        && meta.stderr_bytes == node.stderr.len()
        && meta.transcript_version == versions.transcript
        && meta.output_version == versions.output
        && meta.stderr_version == versions.stderr
}

fn detail_journal_current(node: &TaskNode) -> bool {
    node.detail.as_ref().is_some_and(|meta| meta.synced) && detail_meta_matches_payload(node)
}

fn evict_node_detail_if_terminal(node: &mut TaskNode) {
    if !node.status.is_terminal() || !has_detail_payload(node) {
        return;
    }
    if detail_journal_current(node) {
        clear_detail_payload(node);
    } else if let Some(meta) = node.detail.as_mut().filter(|meta| meta.synced) {
        // A direct legacy-field edit is not represented by the journal. Keep
        // the bytes inline until the next journaling mutation writes a repair
        // snapshot; dropping them here would be silent data loss.
        meta.synced = false;
    }
}

/// Mark externally edited inline detail as not represented by the journal.
/// Recovery code sometimes has to patch a just-loaded snapshot before an
/// Emitter exists; the next emitter migration re-anchors it with one repair
/// snapshot instead of silently trusting a stale journal.
pub(crate) fn mark_detail_unsynced(node: &mut TaskNode) {
    if let Some(meta) = &mut node.detail {
        meta.synced = false;
    }
}

fn read_detail_output(run_dir: &Path, node: &TaskNode) -> std::io::Result<String> {
    read_detail_journal_channels(run_dir, node, DetailChannels::OUTPUT_ONLY)
        .map(|detail| detail.output)
}

/// Digest the final output without materializing transcript/thought/tool-call
/// history. Transcript-chat recovery uses this at startup: restoring a session
/// handle is control metadata, not a reason to hydrate every terminal payload.
pub(crate) fn detail_output_sha256_for_recovery(
    run_dir: &Path,
    node: &TaskNode,
) -> std::io::Result<String> {
    if detail_is_offloaded(node) {
        let output = read_detail_output(run_dir, node)?;
        return Ok(crate::artifacts::sha256_hex(output.as_bytes()));
    }
    Ok(crate::artifacts::sha256_hex(node.output.as_bytes()))
}

/// Hydrate one offloaded node in place. Returns true when bytes were loaded.
/// Nodes whose payloads are already inline are left untouched.
pub(crate) fn hydrate_node_detail(run_dir: &Path, node: &mut TaskNode) -> std::io::Result<bool> {
    if !detail_is_offloaded(node) {
        return Ok(false);
    }
    let replay = read_detail_journal_replay(run_dir, node)?;
    if replay.unanchored {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "journal has {} corrupt line(s) and {} discarded batch(es) without a later reset",
                replay.corrupt_lines, replay.discarded_batches
            ),
        ));
    }
    let detail = replay.detail;
    node.turns = detail.turns;
    node.thoughts = detail.thoughts;
    node.tool_calls = detail.tool_calls;
    node.output = detail.output;
    node.stderr = detail.stderr;
    Ok(true)
}

/// A required detail payload could not be reconstructed from its journal.
/// Unlike the legacy best-effort snapshot path, execution inputs must not
/// treat this as an empty string: the node id is part of the error so callers
/// can fail the correct admission/retry boundary.
#[derive(Debug)]
pub(crate) struct DetailHydrationError {
    pub(crate) node_id: String,
    pub(crate) journal: PathBuf,
    pub(crate) source: std::io::Error,
}

impl fmt::Display for DetailHydrationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "loading detail journal for '{}' ({}): {}",
            self.node_id,
            self.journal.display(),
            self.source
        )
    }
}

impl std::error::Error for DetailHydrationError {}

/// Strict selective hydration for payload-required consumers. The first read
/// error is propagated; no successful empty payload is fabricated for it.
pub(crate) fn hydrate_run_details_selective_strict(
    run_dir: &Path,
    state: &mut RunState,
    only: Option<&std::collections::HashSet<String>>,
) -> std::result::Result<usize, DetailHydrationError> {
    let mut hydrated = 0;
    for node in state.nodes.values_mut() {
        if only.is_some_and(|wanted| !wanted.contains(&node.id)) {
            continue;
        }
        match hydrate_node_detail(run_dir, node) {
            Ok(true) => hydrated += 1,
            Ok(false) => {}
            Err(source) => {
                return Err(DetailHydrationError {
                    node_id: node.id.clone(),
                    journal: detail_journal_path(run_dir, node),
                    source,
                });
            }
        }
    }
    Ok(hydrated)
}

/// Hydrate offloaded nodes in a cloned/full representation. Missing or corrupt
/// journals are reported and leave the compact metadata visible rather than
/// fabricating empty payloads as success. `only` restricts journal IO to nodes
/// whose payload the caller will actually consume.
pub fn hydrate_run_details_selective(
    run_dir: &Path,
    state: &mut RunState,
    only: Option<&std::collections::HashSet<String>>,
) -> usize {
    let mut hydrated = 0;
    for node in state.nodes.values_mut() {
        if only.is_some_and(|wanted| !wanted.contains(&node.id)) {
            continue;
        }
        match hydrate_node_detail(run_dir, node) {
            Ok(true) => hydrated += 1,
            Ok(false) => {}
            Err(e) => eprintln!("warning: loading detail journal for '{}': {e}", node.id),
        }
    }
    hydrated
}

pub fn hydrate_run_details(state: &mut RunState) -> usize {
    let Some(run_dir) = state.out_dir.clone() else {
        return 0;
    };
    hydrate_run_details_selective(&run_dir, state, None)
}

fn take_detail_payload(node: &mut TaskNode) -> NodeDetailSnapshot {
    NodeDetailSnapshot {
        turns: std::mem::take(&mut node.turns),
        thoughts: std::mem::take(&mut node.thoughts),
        tool_calls: std::mem::take(&mut node.tool_calls),
        output: std::mem::take(&mut node.output),
        stderr: std::mem::take(&mut node.stderr),
    }
}

fn restore_detail_payload(node: &mut TaskNode, detail: NodeDetailSnapshot) {
    node.turns = detail.turns;
    node.thoughts = detail.thoughts;
    node.tool_calls = detail.tool_calls;
    node.output = detail.output;
    node.stderr = detail.stderr;
}

/// Clone the persistence projection without cloning journaled payloads. The
/// authoritative state is borrowed mutably only long enough to move those
/// payloads aside, clone the now-small shell, and move the same allocations
/// back. This is the key persister-churn invariant: a 26 MiB streaming detail
/// must not be deep-copied once per second merely to be omitted from JSON.
fn clone_projected_detail_except(
    state: &mut RunState,
    keep: Option<&std::collections::HashSet<String>>,
) -> RunState {
    let mut parked = Vec::new();
    for (id, node) in &mut state.nodes {
        if detail_journal_current(node)
            && has_detail_payload(node)
            && !keep.is_some_and(|keep| keep.contains(id))
        {
            parked.push((id.clone(), take_detail_payload(node)));
        }
    }
    let projected = state.clone();
    for (id, detail) in parked {
        if let Some(node) = state.nodes.get_mut(&id) {
            restore_detail_payload(node, detail);
        }
    }
    projected
}

pub(crate) fn clone_projected_for_persist(state: &mut RunState) -> RunState {
    clone_projected_detail_except(state, None)
}

/// The representation safe to write as `state.json`: full scheduling and
/// control metadata, but no copy of detail payloads already present in the
/// append-only journal. Unsynced/legacy payloads stay inline as a correctness
/// fallback and are migrated when the run is next loaded or mutated.
pub(crate) fn projected_for_persist(state: &RunState) -> RunState {
    let mut projected = state.clone();
    for node in projected.nodes.values_mut() {
        if detail_journal_current(node) {
            clear_detail_payload(node);
        }
    }
    projected
}

fn detail_snapshot_events(node: &TaskNode) -> Vec<DetailEvent> {
    let mut events = vec![DetailEvent::Reset];
    events.extend(
        node.turns
            .iter()
            .enumerate()
            .map(|(index, turn)| DetailEvent::Turn {
                index,
                role: turn.role,
                ts: turn.ts,
                text: turn.text.clone(),
            }),
    );
    events.extend(
        node.thoughts
            .iter()
            .enumerate()
            .map(|(index, thought)| DetailEvent::Thought {
                index,
                ts: thought.ts,
                text: thought.text.clone(),
            }),
    );
    events.extend(
        node.tool_calls
            .iter()
            .enumerate()
            .map(|(index, call)| DetailEvent::Tool {
                index,
                call: call.clone(),
            }),
    );
    if !node.output.is_empty() {
        events.push(DetailEvent::OutputSet {
            text: node.output.clone(),
        });
    }
    if !node.stderr.is_empty() {
        events.push(DetailEvent::StderrSet {
            text: node.stderr.clone(),
        });
    }
    events
}

/// Mutation helper for the heavy detail fields. It applies changes to the
/// in-memory node while recording the smallest journal events that reproduce
/// them. Non-detail fields remain reachable through `DerefMut` so one state
/// mutation (and therefore one revision) can commit a whole attempt.
pub(crate) struct DetailOps<'a> {
    node: &'a mut TaskNode,
    events: Vec<DetailEvent>,
}

impl std::ops::Deref for DetailOps<'_> {
    type Target = TaskNode;

    fn deref(&self) -> &Self::Target {
        self.node
    }
}

impl std::ops::DerefMut for DetailOps<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.node
    }
}

impl<'a> DetailOps<'a> {
    fn new(node: &'a mut TaskNode) -> Self {
        Self {
            node,
            events: Vec::new(),
        }
    }

    pub(crate) fn push_turn(&mut self, role: Role, text: impl Into<String>) -> usize {
        let turn = Turn {
            role,
            text: text.into(),
            ts: now_secs(),
        };
        let index = self.node.turns.len();
        self.events.push(DetailEvent::Turn {
            index,
            role: turn.role,
            ts: turn.ts,
            text: turn.text.clone(),
        });
        self.node.turns.push(turn);
        index
    }

    pub(crate) fn append_turn_text(&mut self, index: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(turn) = self.node.turns.get_mut(index) {
            turn.text.push_str(text);
            self.events.push(DetailEvent::TurnAppend {
                index,
                text: text.to_owned(),
            });
        }
    }

    pub(crate) fn replace_turn_text(&mut self, index: usize, next: impl Into<String>) {
        let next = next.into();
        let Some(turn) = self.node.turns.get_mut(index) else {
            return;
        };
        if !next.starts_with(turn.text.as_str()) {
            self.node.detail_epoch = self.node.detail_epoch.saturating_add(1);
            turn.text = next.clone();
            self.events.push(DetailEvent::Turn {
                index,
                role: turn.role,
                ts: turn.ts,
                text: next,
            });
        } else if next.len() > turn.text.len() {
            let append = next[turn.text.len()..].to_owned();
            turn.text.push_str(&append);
            self.events.push(DetailEvent::TurnAppend {
                index,
                text: append,
            });
        }
    }

    pub(crate) fn replace_last_agent_turn(&mut self, next: impl Into<String>) -> usize {
        let next = next.into();
        if let Some(index) = self
            .node
            .turns
            .iter()
            .rposition(|turn| turn.role == Role::Agent)
        {
            self.replace_turn_text(index, next);
            index
        } else {
            self.push_turn(Role::Agent, next)
        }
    }

    pub(crate) fn push_thought(&mut self, text: impl Into<String>) -> usize {
        let thought = ThoughtEntry {
            text: text.into(),
            ts: now_secs(),
        };
        let index = self.node.thoughts.len();
        self.events.push(DetailEvent::Thought {
            index,
            ts: thought.ts,
            text: thought.text.clone(),
        });
        self.node.thoughts.push(thought);
        index
    }

    pub(crate) fn append_thought_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let index = self.node.thoughts.len().saturating_sub(1);
        if let Some(thought) = self.node.thoughts.last_mut() {
            thought.text.push_str(text);
            self.events.push(DetailEvent::ThoughtAppend {
                index,
                text: text.to_owned(),
            });
        }
    }

    pub(crate) fn push_tool_call(&mut self, call: ToolCallNode) -> usize {
        let index = self.node.tool_calls.len();
        self.events.push(DetailEvent::Tool {
            index,
            call: call.clone(),
        });
        self.node.tool_calls.push(call);
        index
    }

    pub(crate) fn ensure_tool_call(&mut self, id: &str) -> usize {
        if let Some(index) = self.node.tool_calls.iter().position(|call| call.id == id) {
            return index;
        }
        self.push_tool_call(ToolCallNode {
            id: id.to_owned(),
            title: None,
            kind: None,
            status: None,
            exit_code: None,
            output: String::new(),
            ts: now_secs(),
        })
    }

    pub(crate) fn patch_tool_call(
        &mut self,
        index: usize,
        title: Option<String>,
        kind: Option<String>,
        status: Option<String>,
        exit_code: Option<i32>,
    ) {
        let Some(call) = self.node.tool_calls.get_mut(index) else {
            return;
        };
        let id = call.id.clone();
        let mut changed = false;
        if let Some(title) = &title {
            call.title = Some(title.clone());
            changed = true;
        }
        if let Some(kind) = &kind {
            call.kind = Some(kind.clone());
            changed = true;
        }
        if let Some(status) = &status {
            call.status = Some(status.clone());
            changed = true;
        }
        if let Some(exit_code) = exit_code {
            call.exit_code = Some(exit_code);
            changed = true;
        }
        if changed {
            self.events.push(DetailEvent::ToolMeta {
                index,
                id,
                title,
                kind,
                status,
                exit_code,
            });
        }
    }

    pub(crate) fn append_tool_output(&mut self, index: usize, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(call) = self.node.tool_calls.get_mut(index) {
            call.output.push_str(text);
            self.events.push(DetailEvent::ToolOutputAppend {
                index,
                text: text.to_owned(),
            });
        }
    }

    pub(crate) fn set_tool_output(&mut self, index: usize, next: impl Into<String>) {
        let next = next.into();
        let Some(call) = self.node.tool_calls.get_mut(index) else {
            return;
        };
        if next == call.output {
            return;
        }
        if next.starts_with(call.output.as_str()) {
            let append = next[call.output.len()..].to_owned();
            call.output.push_str(&append);
            self.events.push(DetailEvent::ToolOutputAppend {
                index,
                text: append,
            });
        } else {
            call.output = next.clone();
            self.events
                .push(DetailEvent::ToolOutputSet { index, text: next });
        }
    }

    fn set_detail_text(
        current: &mut String,
        epoch: &mut u64,
        next: String,
    ) -> (Option<String>, bool) {
        if next == *current {
            return (None, false);
        }
        if next.starts_with(current.as_str()) {
            let append = next[current.len()..].to_owned();
            current.push_str(&append);
            (Some(append), true)
        } else {
            *epoch = epoch.saturating_add(1);
            *current = next.clone();
            (Some(next), false)
        }
    }

    pub(crate) fn replace_output(&mut self, next: impl Into<String>) {
        let next = next.into();
        let (payload, appended) =
            Self::set_detail_text(&mut self.node.output, &mut self.node.detail_epoch, next);
        match (payload, appended) {
            (Some(text), true) => self.events.push(DetailEvent::OutputAppend { text }),
            (Some(text), false) => self.events.push(DetailEvent::OutputSet { text }),
            (None, _) => {}
        }
    }

    pub(crate) fn replace_stderr(&mut self, next: impl Into<String>) {
        let next = next.into();
        let (payload, appended) =
            Self::set_detail_text(&mut self.node.stderr, &mut self.node.detail_epoch, next);
        match (payload, appended) {
            (Some(text), true) => self.events.push(DetailEvent::StderrAppend { text }),
            (Some(text), false) => self.events.push(DetailEvent::StderrSet { text }),
            (None, _) => {}
        }
    }

    pub(crate) fn clear_details(&mut self, transcript: bool) {
        self.node.detail_epoch = self.node.detail_epoch.saturating_add(1);
        if transcript {
            self.node.turns = Vec::new();
            self.events.push(DetailEvent::TurnsClear);
        }
        self.node.output = String::new();
        self.node.stderr = String::new();
        self.node.thoughts = Vec::new();
        self.node.tool_calls = Vec::new();
        self.events.extend([
            DetailEvent::OutputClear,
            DetailEvent::StderrClear,
            DetailEvent::ThoughtsClear,
            DetailEvent::ToolsClear,
        ]);
    }
}

fn preview_text(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = 0;
    for (idx, ch) in text.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    text[..end].to_owned()
}

fn compact_task_json(task: &crate::config::Task) -> serde_json::Value {
    // Pending spawn decisions need the same configuration metadata the legacy
    // snapshot exposed. Only the free-form brief is capped: it is the one
    // potentially large field, while harness/model/deps/cwd/check/guardrail
    // settings are all decision-bearing.
    let mut value = serde_json::to_value(task).unwrap_or_else(|_| serde_json::json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert("in".into(), preview_text(&task.in_field, 800).into());
    }
    value
}

fn compact_action_json(action: &PendingAction) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": action.id,
        "status": action.status,
        "requested_by": action.requested_by,
        "reason": action.reason.as_deref().map(|r| preview_text(r, 800)),
        "created_at": action.created_at,
        "resolved_at": action.resolved_at,
        "resolution": action.resolution,
    });
    let obj = value.as_object_mut().expect("action object");
    match &action.payload {
        PendingActionKind::Spawn {
            task,
            depth,
            review_round,
            held_downstream,
        } => {
            obj.insert("kind".into(), "spawn".into());
            obj.insert("task".into(), compact_task_json(task));
            obj.insert("depth".into(), (*depth).into());
            obj.insert("review_round".into(), (*review_round).into());
            obj.insert("held_downstream".into(), serde_json::json!(held_downstream));
        }
        PendingActionKind::SpawnBatch {
            tasks,
            depth,
            held_downstream,
        } => {
            obj.insert("kind".into(), "spawn-batch".into());
            obj.insert(
                "tasks".into(),
                tasks.iter().map(compact_task_json).collect(),
            );
            obj.insert("depth".into(), (*depth).into());
            obj.insert("held_downstream".into(), serde_json::json!(held_downstream));
        }
        PendingActionKind::FeedbackIteration {
            reviewer,
            target,
            round,
            verdict,
            tasks,
            held_downstream,
        } => {
            obj.insert("kind".into(), "feedback-iteration".into());
            obj.insert("reviewer".into(), reviewer.clone().into());
            obj.insert("target".into(), target.clone().into());
            obj.insert("round".into(), (*round).into());
            obj.insert("verdict".into(), serde_json::json!(verdict));
            obj.insert(
                "tasks".into(),
                tasks.iter().map(compact_task_json).collect(),
            );
            obj.insert("held_downstream".into(), serde_json::json!(held_downstream));
        }
        PendingActionKind::ReviewEscalation {
            reviewer,
            target,
            round,
            reason,
            verdict,
            proposed_tasks,
            held_downstream,
        } => {
            obj.insert("kind".into(), "review-escalation".into());
            obj.insert("reviewer".into(), reviewer.clone().into());
            obj.insert("target".into(), target.clone().into());
            obj.insert("round".into(), (*round).into());
            obj.insert("reason".into(), preview_text(reason, 800).into());
            obj.insert("verdict".into(), serde_json::json!(verdict));
            obj.insert(
                "proposed_tasks".into(),
                proposed_tasks.iter().map(compact_task_json).collect(),
            );
            obj.insert("held_downstream".into(), serde_json::json!(held_downstream));
        }
        PendingActionKind::Failover {
            node,
            failure,
            attempts,
            same_pair_retry,
            handoffs,
            max_handoffs,
            candidates,
            ask_timeout_secs,
        } => {
            obj.insert("kind".into(), "failover".into());
            obj.insert("node".into(), node.clone().into());
            obj.insert("failure".into(), serde_json::json!(failure));
            obj.insert("attempts".into(), (*attempts).into());
            obj.insert("same_pair_retry".into(), (*same_pair_retry).into());
            obj.insert("handoffs".into(), (*handoffs).into());
            obj.insert("max_handoffs".into(), (*max_handoffs).into());
            obj.insert("candidates".into(), serde_json::json!(candidates));
            obj.insert("ask_timeout_secs".into(), (*ask_timeout_secs).into());
        }
    }
    value
}

fn put<T: Serialize>(obj: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: &T) {
    obj.insert(
        key.to_owned(),
        serde_json::to_value(value).unwrap_or(serde_json::Value::Null),
    );
}

pub(crate) fn compact_node_json(state: &RunState, node: &TaskNode) -> serde_json::Value {
    let versions = detail_versions(node);
    let node_messages: Vec<_> = state
        .messages
        .iter()
        .filter(|m| m.from == node.id || m.to == node.id)
        .collect();
    let messages = node_messages.len() as u64;
    let mut detail = versions.detail;
    detail = mix(detail, messages);
    for message in node_messages {
        detail = mix(detail, text_fingerprint(&message.id));
        detail = mix(detail, text_fingerprint(&message.body));
        detail = mix(detail, message.created_at);
        detail = mix(detail, message.read_at.unwrap_or(0));
    }
    if let Some(proposal) = &node.proposal {
        detail = mix(detail, text_fingerprint(&proposal.hash));
        detail = mix(detail, proposal.status as u8 as u64);
        detail = mix(detail, proposal.turn.unwrap_or(0) as u64);
        detail = mix(detail, u64::from(proposal.valid));
        detail = mix(detail, proposal.placed_at.unwrap_or(0));
        detail = mix(
            detail,
            proposal
                .run_id
                .as_deref()
                .map(text_fingerprint)
                .unwrap_or(0),
        );
        detail = mix(detail, u64::from(proposal.fix_rounds));
        detail = mix(detail, proposal.ts);
    }
    let mut obj = serde_json::Map::new();
    put(&mut obj, "id", &node.id);
    put(&mut obj, "harness", &node.harness);
    put(&mut obj, "model", &node.model);
    if node.role.is_some() || state.kind == RunKind::Crew {
        put(&mut obj, "role", &node.role);
    }
    put(&mut obj, "has_session", &node.session.is_some());
    if let Some(resumable) = node.resumable {
        put(&mut obj, "resumable", &resumable);
    } else if state.kind == RunKind::Crew {
        put(&mut obj, "resumable", &true);
    }
    put(&mut obj, "optional", &node.optional);
    put(&mut obj, "permission_mode", &node.permission_mode);
    put(&mut obj, "depends_on", &node.depends_on);
    put(&mut obj, "spawned_by", &node.spawned_by);
    put(&mut obj, "reviews", &node.reviews);
    put(&mut obj, "continues", &node.continues);
    put(&mut obj, "depth", &node.depth);
    put(&mut obj, "iteration", &node.iteration);
    put(&mut obj, "review_round", &node.review_round);
    put(&mut obj, "review_verdict", &node.review_verdict);
    put(&mut obj, "status", &node.status);
    put(&mut obj, "recovered_at", &node.recovered_at);
    put(&mut obj, "session", &node.session);
    put(&mut obj, "exit_code", &node.exit_code);
    put(&mut obj, "progress", &node.progress);
    put(&mut obj, "queued_at", &node.queued_at);
    put(&mut obj, "started_at", &node.started_at);
    put(&mut obj, "finished_at", &node.finished_at);
    put(&mut obj, "ask", &node.ask);
    put(&mut obj, "questions", &node.questions);
    put(&mut obj, "compare", &node.compare);
    put(&mut obj, "derby", &node.derby);
    put(&mut obj, "metrics", &node.metrics);
    if let Some(until) = crate::limits::active_for(&node.harness, node.model.as_deref(), now_secs())
    {
        put(&mut obj, "rate_limited_until", &until);
    }
    put(&mut obj, "attempts", &node.attempts);
    put(&mut obj, "nudges", &node.nudges);
    put(&mut obj, "turns_count", &node.turns_count());
    put(&mut obj, "thoughts_count", &node.thoughts_count());
    put(&mut obj, "tool_calls_count", &node.tool_calls_count());
    put(&mut obj, "output_len", &node.output_len());
    put(&mut obj, "stderr_len", &node.stderr_len());
    put(&mut obj, "output_preview", &node.output_preview());
    put(&mut obj, "stderr_preview", &node.stderr_preview());
    put(&mut obj, "proposal_present", &node.proposal.is_some());
    if let Some(proposal) = &node.proposal {
        // Hidden planner panels need the decision indicator without downloading
        // the chat history. The heavy raw YAML/spec/errors stay lazy-detail only.
        put(
            &mut obj,
            "proposal_meta",
            &serde_json::json!({
                "hash": proposal.hash,
                "status": proposal.status,
                "valid": proposal.valid,
                "turn": proposal.turn,
                "placed_at": proposal.placed_at,
                "run_id": proposal.run_id,
                "fix_rounds": proposal.fix_rounds,
                "ts": proposal.ts,
            }),
        );
    }
    put(&mut obj, "messages_count", &messages);
    put(&mut obj, "detail_epoch", &node.detail_epoch);
    put(&mut obj, "detail_version", &format!("{detail:016x}"));
    put(
        &mut obj,
        "transcript_version",
        &format!("{:016x}", versions.transcript),
    );
    put(
        &mut obj,
        "output_version",
        &format!("{:016x}", versions.output),
    );
    put(
        &mut obj,
        "stderr_version",
        &format!("{:016x}", versions.stderr),
    );
    serde_json::Value::Object(obj)
}

/// The compact UI projection: graph topology and decision-bearing state, but
/// none of the append-only transcript/output payloads. `rev` identifies the
/// authoritative state revision; per-node versions identify lazily loaded
/// detail payloads.
pub(crate) fn compact_state_json(state: &RunState, instance: u64) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    obj.insert("v".into(), serde_json::json!(1));
    obj.insert("rev".into(), serde_json::json!(state.rev));
    obj.insert("instance".into(), serde_json::json!(instance));
    obj.insert("run_id".into(), serde_json::json!(state.run_id));
    obj.insert("flow_name".into(), serde_json::json!(state.flow_name));
    obj.insert("kind".into(), serde_json::json!(state.kind));
    obj.insert("is_chat".into(), serde_json::json!(state.is_chat));
    obj.insert("out_dir".into(), serde_json::json!(state.out_dir));
    obj.insert("status".into(), serde_json::json!(state.status));
    obj.insert("levels".into(), serde_json::json!(state.levels));
    obj.insert(
        "nodes".into(),
        serde_json::Value::Object(
            state
                .nodes
                .values()
                .map(|n| (n.id.clone(), compact_node_json(state, n)))
                .collect(),
        ),
    );
    obj.insert(
        "orchestration".into(),
        serde_json::json!(state.orchestration),
    );
    obj.insert(
        "pending_actions".into(),
        serde_json::json!(state
            .pending_actions
            .iter()
            .map(compact_action_json)
            .collect::<Vec<_>>()),
    );
    obj.insert(
        "messages_count".into(),
        serde_json::json!(state.messages.len()),
    );
    if state.kind == RunKind::Crew {
        if let Some(crew) = &state.crew {
            obj.insert(
                "crew".into(),
                serde_json::to_value(crew.compact_summary()).unwrap_or(serde_json::Value::Null),
            );
        }
    }
    obj.insert("created_at".into(), serde_json::json!(state.created_at));
    obj.insert("updated_at".into(), serde_json::json!(state.updated_at));
    serde_json::Value::Object(obj)
}

/// Compact stream instance identifier. `rev` restarts whenever a run state is
/// (re)loaded — process restart, but also any in-process emitter replacement —
/// so revision numbers alone cannot order frames across those boundaries.
/// Combining a process-boot stamp with a per-emitter serial gives every
/// emitter a unique stream instance; browsers invalidate their detail cursors
/// when it changes instead of trusting regressed revisions.
fn next_stream_instance() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;
    static BOOT: OnceLock<u64> = OnceLock::new();
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let boot = *BOOT.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        mix(nanos, u64::from(std::process::id()))
    });
    mix(
        boot,
        SERIAL.fetch_add(1, Ordering::SeqCst).saturating_add(1),
    )
}

type QuestionSignature = (usize, bool, bool);
type NodeSignature = (
    String,
    TaskStatus,
    Vec<String>,
    Vec<QuestionSignature>,
    String,
    Option<String>,
    bool,
    Option<crate::config::PermissionMode>,
);

#[derive(PartialEq, Eq)]
struct SemanticSignature {
    run_status: RunStatus,
    flow_path: PathBuf,
    nodes: Vec<NodeSignature>,
    actions: Vec<(String, PendingActionStatus)>,
    crew_version: Option<u64>,
}

fn semantic_signature(state: &RunState) -> SemanticSignature {
    SemanticSignature {
        run_status: state.status,
        flow_path: state.flow_path.clone(),
        nodes: state
            .nodes
            .iter()
            .map(|(id, n)| {
                (
                    id.clone(),
                    n.status,
                    n.depends_on.clone(),
                    n.questions
                        .iter()
                        .map(|q| (q.id, q.answer.is_some(), q.closed))
                        .collect(),
                    n.harness.clone(),
                    n.model.clone(),
                    n.optional,
                    n.permission_mode,
                )
            })
            .collect(),
        actions: state
            .pending_actions
            .iter()
            .map(|a| (a.id.clone(), a.status))
            .collect(),
        crew_version: state.crew.as_ref().map(|c| c.version),
    }
}

struct EmitterInner {
    state: Arc<Mutex<RunState>>,
    initial_activity_evidence: u64,
    tx: broadcast::Sender<StateChange>,
    compact_tx: broadcast::Sender<Arc<str>>,
    compact_cache: Mutex<(u64, Arc<str>)>,
    compact_encodings: std::sync::atomic::AtomicU64,
    compact_pump: Mutex<Option<tokio::task::JoinHandle<()>>>,
    detail_journal_trust: Mutex<std::collections::HashMap<String, DetailJournalTrust>>,
    detail_journal_full_validations: std::sync::atomic::AtomicU64,
    stream_instance: u64,
}

fn compact_frame_inner(inner: &EmitterInner) -> Arc<str> {
    // Serialize the cache check, projection and encoding. Concurrent initial
    // subscribers otherwise race and encode the same revision twice; equally
    // important, a slower encoder must not overwrite the cache with a stale
    // revision after a newer frame. Compact frames omit the heavy payloads, so
    // holding the state lock for this small serialization is bounded.
    let mut cache = inner.compact_cache.lock().unwrap();
    let state = inner.state.lock().unwrap();
    if cache.0 == state.rev && !cache.1.is_empty() {
        return cache.1.clone();
    }
    let compact = compact_state_json(&state, inner.stream_instance);
    let encoded: Arc<str> = serde_json::to_string(&compact)
        .unwrap_or_else(|_| "{}".to_owned())
        .into();
    inner
        .compact_encodings
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    *cache = (state.rev, encoded.clone());
    encoded
}

async fn compact_pump(
    weak: std::sync::Weak<EmitterInner>,
    mut rx: broadcast::Receiver<StateChange>,
) {
    const WINDOW: std::time::Duration = std::time::Duration::from_millis(250);
    loop {
        let first = match rx.recv().await {
            Ok(change) => change,
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => break,
        };
        let mut urgent = first.urgent;
        let deadline = tokio::time::Instant::now() + WINDOW;
        while !urgent {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(change)) => urgent |= change.urgent,
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                Ok(Err(broadcast::error::RecvError::Closed)) => break,
                Err(_) => break,
            }
        }
        let mut closed = false;
        loop {
            match rx.try_recv() {
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Closed) => {
                    closed = true;
                    break;
                }
                Err(broadcast::error::TryRecvError::Empty) => break,
            }
        }
        let Some(inner) = weak.upgrade() else {
            break;
        };
        // A disconnected last browser leaves the pump alive so a later
        // subscriber can reuse it, but there is no revision to publish while
        // nobody listens. New subscribers read their initial frame directly,
        // so skipping this encoding cannot create a gap.
        if inner.compact_tx.receiver_count() == 0 {
            continue;
        }
        let frame = compact_frame_inner(&inner);
        let _ = inner.compact_tx.send(frame);
        if closed {
            break;
        }
    }
}

fn migrate_detail_journals(initial: &mut RunState) -> bool {
    let Some(run_dir) = initial.out_dir.clone() else {
        return false;
    };
    let mut migrated = false;
    for node in initial.nodes.values_mut() {
        if node.detail.as_ref().is_some_and(|meta| meta.synced) {
            evict_node_detail_if_terminal(node);
            continue;
        }
        if !has_detail_payload(node) {
            continue;
        }
        // Legacy snapshots carry detail inline. The first load under v1 copies
        // that detail once into the append-only journal. This is a repair
        // snapshot (`reset` + complete objects), so a torn earlier journal can
        // never leak bytes from a superseded attempt into the replayed state.
        let events = detail_snapshot_events(node);
        match append_detail_events(&run_dir, node, &events, next_detail_batch(&run_dir, node)) {
            Ok(appended) => {
                refresh_detail_meta(node, true, Some(appended));
                evict_node_detail_if_terminal(node);
                migrated = true;
            }
            Err(e) => {
                refresh_detail_meta(node, false, None);
                eprintln!("warning: migrating detail journal for '{}': {e}", node.id);
            }
        }
    }
    migrated
}

/// The shared, observable handle to a run: the authoritative `RunState` behind a
/// lock, plus a lightweight revision broadcast. Legacy consumers read the full
/// state after a notice; browser consumers use the compact frame pump, which
/// coalesces high-frequency progress before serialization.
///
/// `Clone` is cheap. The executing task, the axum
/// handlers and the persistence layer all hold clones of the same `Emitter`.
#[derive(Clone)]
pub struct Emitter {
    inner: Arc<EmitterInner>,
    event_handler: Option<Arc<EventHandler>>,
    detail_migration_dirty: bool,
}

impl Emitter {
    /// Start an emitter from an initial state. Capacity is bounded; lagging
    /// consumers resynchronize from the authoritative state rather than
    /// queueing full snapshots.
    pub fn new(mut initial: RunState) -> Self {
        let detail_migration_dirty = migrate_detail_journals(&mut initial);
        let initial_activity_evidence = if initial.activity_at.is_none() {
            initial.inferred_activity_at()
        } else {
            0
        };
        for node in initial.nodes.values_mut() {
            node.fill_metrics(now_secs());
        }
        let (tx, _rx) = broadcast::channel(256);
        let (compact_tx, _compact_rx) = broadcast::channel(16);
        Emitter {
            inner: Arc::new(EmitterInner {
                state: Arc::new(Mutex::new(initial)),
                initial_activity_evidence,
                tx,
                compact_tx,
                compact_cache: Mutex::new((u64::MAX, Arc::from(""))),
                compact_encodings: std::sync::atomic::AtomicU64::new(0),
                compact_pump: Mutex::new(None),
                detail_journal_trust: Mutex::new(std::collections::HashMap::new()),
                detail_journal_full_validations: std::sync::atomic::AtomicU64::new(0),
                stream_instance: next_stream_instance(),
            }),
            event_handler: None,
            detail_migration_dirty,
        }
    }

    /// Route execution messages to a frontend. The handler runs on the
    /// emitting task and may be called concurrently.
    pub fn with_event_handler(
        mut self,
        handler: impl Fn(RunEvent<'_>) + Send + Sync + 'static,
    ) -> Self {
        self.event_handler = Some(Arc::new(handler));
        self
    }

    pub(crate) fn emit(&self, event: RunEvent<'_>) {
        if let Some(handler) = &self.event_handler {
            handler(event);
        } else {
            match event {
                RunEvent::Started(..) | RunEvent::Watchdog(..) => {}
                RunEvent::Notice(..) => eprintln!("{event}"),
                _ => println!("{event}"),
            }
        }
    }

    /// The current snapshot (cloned out of the lock). Legacy CLI/API consumers
    /// still use this full representation; browser UI consumers do not.
    pub fn snapshot(&self) -> RunState {
        let mut snapshot = self.inner.state.lock().unwrap().clone();
        hydrate_run_details(&mut snapshot);
        snapshot
    }

    /// Strict full legacy representation: every journal-backed payload is either
    /// hydrated or the caller receives the first per-node storage error. This is
    /// the mutation-acknowledgement contract; a response must not silently
    /// fabricate empty detail when its journal is temporarily unavailable.
    pub(crate) fn try_snapshot(&self) -> std::result::Result<RunState, DetailHydrationError> {
        let mut snapshot = self.inner.state.lock().unwrap().clone();
        if let Some(run_dir) = snapshot.out_dir.clone() {
            hydrate_run_details_selective_strict(&run_dir, &mut snapshot, None)?;
        }
        Ok(snapshot)
    }

    /// Full representation while hydrating only the nodes whose heavy payload
    /// the caller will consume. The projection step does not deep-copy journaled
    /// payloads of neighbouring nodes, and their journal files are never opened.
    pub(crate) fn snapshot_hydrating<I, S>(&self, ids: I) -> RunState
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let wanted: std::collections::HashSet<String> =
            ids.into_iter().map(|id| id.as_ref().to_owned()).collect();
        let mut snapshot = {
            let mut state = self.inner.state.lock().unwrap();
            // Requested nodes keep any memory-resident bytes: a transient
            // journal read error must not erase detail the authoritative
            // state still has. Only neighbours are projected away unread.
            clone_projected_detail_except(&mut state, Some(&wanted))
        };
        if let Some(run_dir) = snapshot.out_dir.clone() {
            hydrate_run_details_selective(&run_dir, &mut snapshot, Some(&wanted));
        }
        snapshot
    }

    /// Strict variant of [`Self::snapshot_hydrating`] for consumers that will
    /// execute or evaluate using the payload. A missing/corrupt journal is an
    /// error at the admission boundary rather than an authoritative empty input.
    pub(crate) fn try_snapshot_hydrating<I, S>(
        &self,
        ids: I,
    ) -> std::result::Result<RunState, DetailHydrationError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let wanted: std::collections::HashSet<String> =
            ids.into_iter().map(|id| id.as_ref().to_owned()).collect();
        let mut snapshot = {
            let mut state = self.inner.state.lock().unwrap();
            clone_projected_detail_except(&mut state, Some(&wanted))
        };
        if let Some(run_dir) = snapshot.out_dir.clone() {
            hydrate_run_details_selective_strict(&run_dir, &mut snapshot, Some(&wanted))?;
        }
        Ok(snapshot)
    }

    fn mark_detail_journal_trusted(&self, run_dir: &Path, node: &TaskNode) {
        let Some(meta) = node.detail.as_ref().filter(|meta| meta.synced) else {
            return;
        };
        let Ok(fingerprint) = detail_journal_fingerprint(&detail_journal_path(run_dir, node))
        else {
            return;
        };
        self.inner.detail_journal_trust.lock().unwrap().insert(
            node.id.clone(),
            DetailJournalTrust {
                fingerprint,
                journal_bytes: meta.journal_bytes,
                batches: meta.batches,
            },
        );
    }

    fn invalidate_detail_journal_trust(&self, node_id: &str) {
        self.inner
            .detail_journal_trust
            .lock()
            .unwrap()
            .remove(node_id);
    }

    fn detail_journal_trusted(&self, run_dir: &Path, node: &TaskNode) -> bool {
        let Some(meta) = node.detail.as_ref().filter(|meta| meta.synced) else {
            return false;
        };
        let Ok(fingerprint) = detail_journal_fingerprint(&detail_journal_path(run_dir, node))
        else {
            return false;
        };
        self.inner
            .detail_journal_trust
            .lock()
            .unwrap()
            .get(&node.id)
            .is_some_and(|trusted| {
                trusted.fingerprint == fingerprint
                    && trusted.journal_bytes == meta.journal_bytes
                    && trusted.batches == meta.batches
            })
    }

    fn committed_detail_invalid_incremental(
        &self,
        run_dir: Option<&Path>,
        node: &TaskNode,
        repair: bool,
        first_generation: bool,
    ) -> std::io::Result<bool> {
        if repair || first_generation || node.detail.is_none() {
            return Ok(false);
        }
        if let Some(run_dir) = run_dir {
            if self.detail_journal_trusted(run_dir, node) {
                return Ok(false);
            }
        }
        self.inner
            .detail_journal_full_validations
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        committed_detail_invalid(run_dir, node, repair, first_generation)
    }

    #[cfg(test)]
    fn detail_journal_full_validation_count(&self) -> u64 {
        self.inner
            .detail_journal_full_validations
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Persistence-only access to the authoritative state. Unlike an `Emitter`
    /// clone, this handle does not keep the broadcast sender alive, so dropping
    /// the run still closes subscriptions and lets the writer exit.
    pub(crate) fn state_handle(&self) -> Arc<Mutex<RunState>> {
        self.inner.state.clone()
    }

    /// Whether construction migrated legacy inline detail into journals. The
    /// loader uses this to write the compact projection once; constructors do
    /// not publish a synthetic mutation because migration is a storage-format
    /// change, not run activity.
    pub(crate) fn detail_migration_dirty(&self) -> bool {
        self.detail_migration_dirty
    }

    /// The current bounded persistence projection without hydrating detail.
    pub fn persistence_snapshot(&self) -> RunState {
        let mut state = self.inner.state.lock().unwrap();
        clone_projected_for_persist(&mut state)
    }

    /// Read the authoritative state without cloning neighbouring nodes. Keep
    /// the closure cheap: it runs under the state lock.
    pub(crate) fn read<F: FnOnce(&RunState) -> T, T>(&self, f: F) -> T {
        let state = self.inner.state.lock().unwrap();
        f(&state)
    }

    pub(crate) fn effective_activity_at(&self, state: &RunState) -> u64 {
        state.effective_activity_from_evidence(self.inner.initial_activity_evidence)
    }

    pub(crate) fn activity_order_key(&self, state: &RunState) -> (u64, u64, u64) {
        (
            self.effective_activity_at(state),
            state.created_at,
            run_id_numeric_suffix(&state.run_id),
        )
    }

    /// Subscribe to lightweight revision notices.
    pub fn subscribe(&self) -> broadcast::Receiver<StateChange> {
        self.inner.tx.subscribe()
    }

    /// The current compact UI frame, encoded at most once per revision on this run.
    pub(crate) fn compact_frame(&self) -> Arc<str> {
        compact_frame_inner(&self.inner)
    }

    /// Stream instance of this emitter: changes across restarts/reloads, so
    /// browsers can invalidate detail cursors when revision numbers restart.
    pub(crate) fn stream_instance(&self) -> u64 {
        self.inner.stream_instance
    }

    /// Number of compact JSON encodings performed on this run. Frames are
    /// shared across subscribers, so this is a per-run counter rather than a
    /// per-client counter.
    #[cfg(test)]
    pub(crate) fn compact_encoding_count(&self) -> u64 {
        self.inner
            .compact_encodings
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Subscribe to compact UI frames and lazily start this run's coalescing
    /// pump. The pump holds only a weak reference, so it cannot keep a run alive.
    pub(crate) fn subscribe_compact(&self) -> broadcast::Receiver<Arc<str>> {
        let rx = self.inner.compact_tx.subscribe();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let mut guard = self.inner.compact_pump.lock().unwrap();
            if guard.as_ref().is_none_or(|task| task.is_finished()) {
                let weak = Arc::downgrade(&self.inner);
                let notices = self.inner.tx.subscribe();
                *guard = Some(handle.spawn(compact_pump(weak, notices)));
            }
        }
        rx
    }

    /// Mutate the state under the lock, stamp `updated_at`, recompute the run
    /// status, then publish a lightweight revision notice. The closure runs
    /// while the lock is held, so keep it cheap. This legacy detail-capable
    /// funnel is fallible: if a journal-backed payload cannot first be
    /// reconstructed, the closure is not run at all rather than letting it
    /// operate on an incomplete compact shell.
    pub fn mutate<F: FnOnce(&mut RunState) -> T, T>(
        &self,
        f: F,
    ) -> std::result::Result<T, DetailMutationError> {
        self.mutate_inner(true, |st| (f(st), true))
            .map(|(result, _)| result)
    }

    /// Control-plane mutation whose caller guarantees that no heavy detail
    /// field is touched. This bypasses the exact direct-write audit needed by
    /// the general `mutate` funnel; high-frequency progress bookkeeping would
    /// otherwise rescan multi-megabyte output once per heartbeat.
    pub(crate) fn mutate_control<F: FnOnce(&mut RunState) -> T, T>(&self, f: F) -> T {
        self.mutate_inner(false, |st| (f(st), true))
            .expect("control-only mutations never hydrate detail journals")
            .0
    }

    pub(crate) fn mutate_control_if_changed<F: FnOnce(&mut RunState) -> bool>(&self, f: F) -> bool {
        self.mutate_control_if_changed_result(|st| ((), f(st))).1
    }

    pub(crate) fn mutate_control_if_changed_result<F: FnOnce(&mut RunState) -> (T, bool), T>(
        &self,
        f: F,
    ) -> (T, bool) {
        self.mutate_inner(false, f)
            .expect("control-only mutations never hydrate detail journals")
    }

    fn mutate_inner<F: FnOnce(&mut RunState) -> (T, bool), T>(
        &self,
        audit_detail_writes: bool,
        f: F,
    ) -> std::result::Result<(T, bool), DetailMutationError> {
        let mut st = self.inner.state.lock().unwrap();
        if audit_detail_writes {
            // `mutate` is the legacy detail-capable funnel. Once a terminal
            // payload is journal-owned, an empty in-memory shell is not a
            // authoritative complete value: hydrating first is the only
            // unambiguous ownership rule. In particular, direct replacement
            // with an empty string must mean "clear this channel", not
            // "the compact shell happened to be empty". Control-only callers
            // use `mutate_control` and do not pay this journal IO.
            if let Some(run_dir) = st.out_dir.clone() {
                for node in st.nodes.values_mut() {
                    if detail_is_offloaded(node) {
                        if let Err(e) = hydrate_node_detail(&run_dir, node) {
                            eprintln!(
                                "warning: hydrating detail journal before legacy mutation for '{}': {e}",
                                node.id
                            );
                            return Err(DetailMutationError::Hydrate(e));
                        }
                    }
                }
            }
        }
        let semantic_before = semantic_signature(&st);
        let detail_before = audit_detail_writes.then(|| detail_audit_baselines(&st));
        let before: Vec<_> = st
            .nodes
            .iter()
            .map(|(id, n)| (id.clone(), n.status, n.questions.len()))
            .collect();
        let (result, changed) = f(&mut st);
        if !changed {
            return Ok((result, false));
        }
        if let Some(before) = detail_before {
            let run_dir = st.out_dir.clone();
            for (id, was) in before {
                if let Some(node) = st.nodes.get_mut(&id) {
                    if detail_payload_audit(node) != was.digest {
                        // A direct write cannot reuse the old lazy-detail cursors:
                        // unlike DetailOps it carries no append/replace distinction.
                        // Conservatively reset the client epoch even when the edit
                        // happened to be a suffix append.
                        node.detail_epoch = node.detail_epoch.saturating_add(1);
                        if was.offloaded {
                            if let Some(run_dir) = run_dir.as_deref() {
                                merge_offloaded_direct_edit(run_dir, node);
                            }
                        }
                        if let Some(meta) = node.detail.as_mut().filter(|meta| meta.synced) {
                            // A write bypassed DetailOps. It may be perfectly
                            // legitimate recovery/editor code, but the journal
                            // does not represent it; keep the bytes inline until
                            // the next journaled mutation writes a repair.
                            meta.synced = false;
                        }
                    }
                }
            }
        }
        let now = now_secs();
        for (id, was, questions) in before {
            let Some(n) = st.nodes.get_mut(&id) else {
                continue;
            };
            if n.questions.len() > questions && n.metrics.is_some() {
                let new = count(n.questions.len() - questions);
                let metrics = n.metrics_mut();
                metrics.asks = metrics.asks.saturating_add(new);
            }
            if n.status == was {
                continue;
            }
            if n.status == TaskStatus::Queued {
                n.queued_at = Some(now);
                n.started_at = None;
                n.progress = Progress::default();
                n.exit_code = None;
            }
            if was == TaskStatus::Waiting {
                if let Some(a) = n.attempts.last_mut() {
                    a.waiting_ended_at = Some(now);
                }
            }
            if n.status == TaskStatus::Done {
                n.recovered_at = None;
            }
            if n.status.is_terminal() {
                // A driver error or stop can settle a node outside an ordinary
                // attempt verdict. Close a span only if execution really began.
                if let Some(a) = n.attempts.last_mut().filter(|a| a.ended_at.is_none()) {
                    a.ended_at = Some(now);
                    a.status = Some(n.status.label().to_string());
                }
                if !was.is_terminal() {
                    n.finished_at = Some(now);
                }
            } else {
                n.finished_at = None;
            }
        }
        for node in st.nodes.values_mut() {
            evict_node_detail_if_terminal(node);
            node.fill_metrics(now);
        }
        st.recompute_status();
        st.updated_at = now;
        st.activity_at = Some(now);
        st.rev = st.rev.saturating_add(1);
        let change = StateChange {
            rev: st.rev,
            urgent: semantic_signature(&st) != semantic_before,
        };
        drop(st);
        // A broadcast error only means there are no subscribers right now;
        // the state is still correct and persisted by the caller. Notice that
        // the mutex guard is released before publishing (RES-1): subscribers
        // never inherit a priority inversion behind state mutation.
        let _ = self.inner.tx.send(change);
        Ok((result, true))
    }

    /// Mutate one node's heavy detail through the journaling helper. The
    /// journal append happens in the same critical section as the memory
    /// mutation. That keeps the ordering requirement simple and auditable:
    /// once a revision is visible, either its detail events are durable in the
    /// journal (`synced`) or the next state projection must inline the payloads
    /// as a fallback (`!synced`). If the journal cannot be read to reconstruct
    /// the pre-mutation payload, the closure is not run at all: appending a
    /// delta or reset derived from the empty compact shell would destroy the
    /// last trustworthy journal reference.
    fn mutate_node_detail_core<F, G, R>(
        &self,
        id: &str,
        f: F,
        after_node: G,
        skip_terminal_before_hydration: bool,
    ) -> std::result::Result<(Option<R>, bool), DetailMutationError>
    where
        F: FnOnce(&mut DetailOps<'_>) -> (R, bool),
        G: FnOnce(&mut RunState),
    {
        self.mutate_inner(false, |st| {
            if !st.nodes.contains_key(id) {
                return (Ok((None, false)), false);
            }
            if skip_terminal_before_hydration
                && st
                    .nodes
                    .get(id)
                    .is_some_and(|node| node.status.is_terminal())
            {
                return (Ok((None, false)), false);
            }
            if st.nodes.get(id).is_some_and(detail_is_offloaded) {
                let Some(run_dir) = st.out_dir.clone() else {
                    return (
                        Err(DetailMutationError::Hydrate(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "run directory is not recorded",
                        ))),
                        false,
                    );
                };
                let node = st.nodes.get_mut(id).expect("existence checked");
                if let Err(e) = hydrate_node_detail(&run_dir, node) {
                    eprintln!("warning: hydrating detail journal for '{id}': {e}");
                    self.invalidate_detail_journal_trust(id);
                    return (Err(DetailMutationError::Hydrate(e)), false);
                }
                self.mark_detail_journal_trusted(&run_dir, node);
            }
            let Some(node) = st.nodes.get_mut(id) else {
                return (Ok((None, false)), false);
            };
            let run_dir = st.out_dir.clone();
            let tail_diverged = run_dir
                .as_deref()
                .is_some_and(|dir| detail_journal_tail_diverged(dir, node));
            let first_generation = node.detail.is_none();
            let repair = tail_diverged
                || node.detail.as_ref().is_some_and(|meta| !meta.synced)
                || node.detail.as_ref().is_some_and(|meta| meta.schema < 2)
                || (node.detail.as_ref().is_some_and(|meta| meta.synced)
                    && !detail_meta_matches_payload(node))
                || (node.detail.is_none() && has_detail_payload(node));
            let committed_invalid = match self.committed_detail_invalid_incremental(
                run_dir.as_deref(),
                node,
                repair,
                first_generation,
            ) {
                Ok(invalid) => invalid,
                Err(e) => return (Err(DetailMutationError::Validate(e)), false),
            };
            let (result, mut events, changed) = {
                let mut ops = DetailOps::new(node);
                let (result, changed) = f(&mut ops);
                (result, ops.events, changed)
            };
            if !changed {
                return (Ok((Some(result), false)), false);
            }
            if let Some(run_dir) = run_dir {
                if repair {
                    // After an I/O failure, direct legacy edit, or a torn tail
                    // the exact event boundary is unknowable. Re-anchor the
                    // journal with one reset snapshot of the post-mutation
                    // detail; subsequent changes are small append events again.
                    events = detail_snapshot_events(node);
                } else if first_generation && !events.is_empty() {
                    // A node id's journal file can survive graph removal and
                    // re-addition. Every new logical generation therefore starts
                    // with an explicit reset even when the freshly added node
                    // itself was still empty.
                    events.insert(0, DetailEvent::Reset);
                }
                let starts_generation = matches!(events.first(), Some(DetailEvent::Reset));
                if committed_invalid && !starts_generation {
                    // Never publish a delta against a committed prefix that no
                    // longer replays to its pre-image. Corruption may be in the
                    // middle of the file even when the tail length still matches.
                    events = detail_snapshot_events(node);
                }
                if !events.is_empty() {
                    let batch = next_detail_batch(&run_dir, node);
                    match append_detail_events(&run_dir, node, &events, batch) {
                        Ok(appended) => {
                            refresh_detail_meta(node, true, Some(appended));
                            self.mark_detail_journal_trusted(&run_dir, node);
                        }
                        Err(e) => {
                            refresh_detail_meta(node, false, None);
                            self.invalidate_detail_journal_trust(id);
                            eprintln!("warning: appending detail journal for '{id}': {e}");
                        }
                    }
                }
            }
            evict_node_detail_if_terminal(node);
            after_node(st);
            (Ok((Some(result), true)), true)
        })
        .expect("control-only mutations never hydrate detail journals")
        .0
    }

    pub(crate) fn mutate_node_detail<F, R>(
        &self,
        id: &str,
        f: F,
    ) -> std::result::Result<Option<R>, DetailMutationError>
    where
        F: FnOnce(&mut DetailOps<'_>) -> R,
    {
        self.mutate_node_detail_core(id, |ops| (f(ops), true), |_| {}, false)
            .map(|(result, _)| result)
    }

    /// Mutate the detail of several nodes plus graph control state in one
    /// revision. Hydration is intentionally a separate fail-closed phase: if
    /// any journal cannot be read, no node closure and no control hook runs.
    /// Once closures run, an append failure is represented as that node's
    /// inline fallback, so it cannot split the control revision.
    pub(crate) fn mutate_nodes_detail_with_state<F, G>(
        &self,
        ids: &[String],
        mut f: F,
        after_nodes: G,
    ) -> std::result::Result<bool, DetailMutationError>
    where
        F: FnMut(&str, &mut DetailOps<'_>),
        G: FnOnce(&mut RunState),
    {
        self.mutate_inner(false, |st| {
            let mut unique = Vec::new();
            for id in ids {
                if !unique.iter().any(|seen| seen == id) {
                    unique.push(id.clone());
                }
            }
            let run_dir = st.out_dir.clone();
            for id in &unique {
                if st.nodes.get(id).is_some_and(detail_is_offloaded) {
                    let Some(run_dir) = run_dir.as_deref() else {
                        return (
                            Err(DetailMutationError::Hydrate(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "run directory is not recorded",
                            ))),
                            false,
                        );
                    };
                    let node = st.nodes.get_mut(id).expect("existence checked");
                    if let Err(e) = hydrate_node_detail(run_dir, node) {
                        eprintln!("warning: hydrating detail journal for '{id}': {e}");
                        self.invalidate_detail_journal_trust(id);
                        return (Err(DetailMutationError::Hydrate(e)), false);
                    }
                    self.mark_detail_journal_trusted(run_dir, node);
                }
            }

            let mut committed_invalid = std::collections::HashMap::new();
            for id in &unique {
                let Some(node) = st.nodes.get(id) else {
                    continue;
                };
                let tail_diverged = run_dir
                    .as_deref()
                    .is_some_and(|dir| detail_journal_tail_diverged(dir, node));
                let first_generation = node.detail.is_none();
                let repair = tail_diverged
                    || node.detail.as_ref().is_some_and(|meta| !meta.synced)
                    || node.detail.as_ref().is_some_and(|meta| meta.schema < 2)
                    || (node.detail.as_ref().is_some_and(|meta| meta.synced)
                        && !detail_meta_matches_payload(node))
                    || (node.detail.is_none() && has_detail_payload(node));
                match self.committed_detail_invalid_incremental(
                    run_dir.as_deref(),
                    node,
                    repair,
                    first_generation,
                ) {
                    Ok(invalid) => {
                        committed_invalid.insert(id.clone(), invalid);
                    }
                    Err(e) => return (Err(DetailMutationError::Validate(e)), false),
                }
            }

            for id in &unique {
                let Some(node) = st.nodes.get_mut(id) else {
                    continue;
                };
                let tail_diverged = run_dir
                    .as_deref()
                    .is_some_and(|dir| detail_journal_tail_diverged(dir, node));
                let first_generation = node.detail.is_none();
                let repair = tail_diverged
                    || node.detail.as_ref().is_some_and(|meta| !meta.synced)
                    || node.detail.as_ref().is_some_and(|meta| meta.schema < 2)
                    || (node.detail.as_ref().is_some_and(|meta| meta.synced)
                        && !detail_meta_matches_payload(node))
                    || (node.detail.is_none() && has_detail_payload(node));
                let mut events = {
                    let mut ops = DetailOps::new(node);
                    f(id, &mut ops);
                    ops.events
                };
                if events.is_empty() {
                    continue;
                }
                if repair {
                    events = detail_snapshot_events(node);
                } else if first_generation {
                    events.insert(0, DetailEvent::Reset);
                }
                let starts_generation = matches!(events.first(), Some(DetailEvent::Reset));
                if committed_invalid.get(id).copied().unwrap_or(false) && !starts_generation {
                    events = detail_snapshot_events(node);
                }
                if let Some(run_dir) = run_dir.as_deref() {
                    let batch = next_detail_batch(run_dir, node);
                    match append_detail_events(run_dir, node, &events, batch) {
                        Ok(appended) => {
                            refresh_detail_meta(node, true, Some(appended));
                            self.mark_detail_journal_trusted(run_dir, node);
                        }
                        Err(e) => {
                            refresh_detail_meta(node, false, None);
                            self.invalidate_detail_journal_trust(id);
                            eprintln!("warning: appending detail journal for '{id}': {e}");
                        }
                    }
                }
                evict_node_detail_if_terminal(node);
            }
            after_nodes(st);
            (Ok(true), true)
        })
        .expect("control-only mutations never hydrate detail journals")
        .0
    }

    /// Same-node detail mutation plus additional whole-graph scheduling edits,
    /// committed in the same critical section and therefore the same revision.
    /// The hook runs after the node-local journal append and before the common
    /// status/metrics bookkeeping, so dependent statuses cannot be persisted a
    /// revision apart from the upstream verdict that invalidated them.
    pub(crate) fn mutate_node_detail_with_state<F, G, R>(
        &self,
        id: &str,
        f: F,
        after_node: G,
    ) -> std::result::Result<Option<R>, DetailMutationError>
    where
        F: FnOnce(&mut DetailOps<'_>) -> R,
        G: FnOnce(&mut RunState),
    {
        self.mutate_node_detail_core(id, |ops| (f(ops), true), after_node, false)
            .map(|(result, _)| result)
    }

    /// Detail mutation variant for control loops that must not mint a revision
    /// when a worker concurrently reached a terminal state first. The closure
    /// returns whether it actually changed the node.
    pub(crate) fn mutate_node_detail_if_changed<F>(
        &self,
        id: &str,
        f: F,
    ) -> std::result::Result<bool, DetailMutationError>
    where
        F: FnOnce(&mut DetailOps<'_>) -> bool,
    {
        self.mutate_node_detail_core(id, |ops| ((), f(ops)), |_| {}, true)
            .map(|(_, changed)| changed)
    }

    pub fn set_status(&self, id: &str, status: TaskStatus) {
        self.mutate_control(|st| {
            if let Some(n) = st.nodes.get_mut(id) {
                n.status = status;
            }
        });
    }

    pub(crate) fn start_execution(&self, id: &str, started_at: u64) {
        self.start_execution_attempt(id, started_at, &AttemptStart::default());
    }

    /// Open an execution span, optionally tagging it with the attempt/invocation
    /// identity and recording the current detail-history offsets. The offsets are
    /// only populated when an identity is present, so legacy Pipeline spans keep
    /// their exact serialized shape.
    pub(crate) fn start_execution_attempt(
        &self,
        id: &str,
        started_at: u64,
        attempt: &AttemptStart,
    ) {
        let harness = self.mutate_control(|st| {
            let n = st.nodes.get_mut(id).expect("claimed node");
            n.status = TaskStatus::Running;
            n.started_at = Some(started_at);
            let bounded = attempt.nonce.is_some() || attempt.invocation_id.is_some();
            n.attempts.push(AttemptSpan {
                started_at,
                ended_at: None,
                status: None,
                verdict: None,
                queued_at: n.queued_at,
                execution_ended_at: None,
                waiting_ended_at: None,
                nonce: attempt.nonce.clone(),
                invocation_id: attempt.invocation_id.clone(),
                turn_start: bounded.then_some(n.turns_count()),
                turn_end: None,
                thought_start: bounded.then_some(n.thoughts_count()),
                thought_end: None,
                tool_start: bounded.then_some(n.tool_calls_count()),
                tool_end: None,
            });
            n.harness.clone()
        });
        self.emit(RunEvent::Started(id, &harness));
    }

    pub(crate) fn end_execution(&self, id: &str, ended_at: u64) {
        self.mutate_control(|st| {
            let n = st.nodes.get_mut(id).expect("claimed node");
            if let Some(a) = n.attempts.last_mut() {
                a.execution_ended_at = Some(ended_at);
            }
            n.status = TaskStatus::Supervising;
        });
    }

    /// Record a transcript turn on a node.
    pub fn append_turn(&self, id: &str, role: Role, text: impl Into<String>) {
        let text = text.into();
        let _ = self.mutate_node_detail(id, |node| {
            node.push_turn(role, text);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, optional: bool) -> (String, String, Option<String>, bool, Vec<String>) {
        (id.into(), "echo".into(), None, optional, vec![])
    }

    fn state() -> RunState {
        RunState::new(
            "r1".into(),
            "demo".into(),
            "demo.yml".into(),
            None,
            vec![vec!["a".into()], vec!["b".into()]],
            &[node("a", false), node("b", false)],
        )
    }

    #[test]
    fn new_starts_created_with_pending_nodes() {
        let st = state();
        assert_eq!(st.status, RunStatus::Created);
        assert_eq!(st.nodes.len(), 2);
        assert_eq!(st.nodes["a"].status, TaskStatus::Pending);
        assert_eq!(st.nodes["a"].harness, "echo");
    }

    #[test]
    fn compact_node_json_surfaces_active_rate_limit_until() {
        let mut st = state();
        st.nodes.get_mut("a").unwrap().harness = "limit-probe".into();
        let absent = compact_node_json(&st, &st.nodes["a"]);
        assert!(absent.get("rate_limited_until").is_none());

        let until = now_secs() + 600;
        crate::limits::note("limit-probe", None, until, now_secs());
        let present = compact_node_json(&st, &st.nodes["a"]);
        assert_eq!(present["rate_limited_until"].as_u64(), Some(until));

        // A different model on the same harness stays unmarked.
        st.nodes.get_mut("a").unwrap().model = Some("other".into());
        let other = compact_node_json(&st, &st.nodes["a"]);
        assert!(other.get("rate_limited_until").is_none());
    }

    #[test]
    fn section_classifies_team_pipeline_and_research() {
        let mut st = state();
        assert_eq!(st.section(), RunSection::Pipeline);
        st.kind = RunKind::Crew;
        assert_eq!(st.section(), RunSection::Team);
        st.kind = RunKind::Pipeline;
        st.origin = Some(RunOrigin::Judge {
            runs: vec!["a".into(), "b".into()],
            name: None,
        });
        assert_eq!(st.section(), RunSection::Research);
        // Legacy judge runs predating `origin` still classify as research.
        let mut legacy = state();
        legacy.flow_name = "run-derby:exp".into();
        assert_eq!(legacy.section(), RunSection::Research);
        // A template-booted run is never research, even with a derby-ish name.
        let mut templated = state();
        templated.flow_name = "run-derby:exp".into();
        templated.origin = Some(RunOrigin::Template {
            path: "x.yml".into(),
        });
        assert_eq!(templated.section(), RunSection::Pipeline);
        // Planner chats file under pipelines.
        let mut chat = state();
        chat.kind = RunKind::Chat;
        assert_eq!(chat.section(), RunSection::Pipeline);
    }

    #[test]
    fn origin_template_relativizes_within_flows_root() {
        let root = Path::new("zori-flows");
        match RunOrigin::template(root, Path::new("zori-flows/team.yml")) {
            RunOrigin::Template { path } => assert_eq!(path, "team.yml"),
            other => panic!("unexpected origin: {other:?}"),
        }
        match RunOrigin::template(root, Path::new("/tmp/elsewhere/x.yml")) {
            RunOrigin::Template { path } => assert!(path.starts_with('/'), "{path}"),
            other => panic!("unexpected origin: {other:?}"),
        }
    }

    #[test]
    fn origin_survives_state_json_round_trip() {
        let mut st = state();
        st.origin = Some(RunOrigin::Judge {
            runs: vec!["r1".into(), "r2".into()],
            name: Some("exp".into()),
        });
        let json = serde_json::to_string(&st).unwrap();
        let back: RunState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.origin, st.origin);
        assert_eq!(back.section(), RunSection::Research);
        // Pre-origin state.json has no `origin` key and reads as None.
        let legacy = serde_json::to_string(&state()).unwrap();
        assert!(!legacy.contains("\"origin\""));
        let back: RunState = serde_json::from_str(&legacy).unwrap();
        assert_eq!(back.origin, None);
    }

    fn legacy_terminal_state() -> RunState {
        let mut st = state();
        st.created_at = 100;
        st.updated_at = 5_000;
        st.activity_at = None;
        st.status = RunStatus::Completed;
        for node in st.nodes.values_mut() {
            node.status = TaskStatus::Done;
        }
        st
    }

    #[test]
    fn terminal_legacy_activity_comes_from_run_evidence_not_updated_at() {
        let mut st = legacy_terminal_state();
        st.nodes.get_mut("a").unwrap().turns.push(Turn {
            role: Role::Agent,
            text: "reply".into(),
            ts: 1_400,
        });
        st.nodes.get_mut("a").unwrap().nudges.push(950);
        st.nodes.get_mut("b").unwrap().attempts.push(AttemptSpan {
            started_at: 800,
            ended_at: Some(1_000),
            status: Some("done".into()),
            verdict: None,
            queued_at: Some(700),
            execution_ended_at: Some(990),
            waiting_ended_at: None,
            ..Default::default()
        });
        st.messages.push(AgentMessage {
            id: "msg-1".into(),
            from: "a".into(),
            to: "b".into(),
            body: "note".into(),
            created_at: 1_100,
            read_at: Some(1_200),
        });
        let mut action = escalation_action(None);
        action.created_at = 300;
        action.resolved_at = Some(1_300);
        st.pending_actions.push(action);

        assert_eq!(st.inferred_activity_at(), 1_400);
        assert_eq!(st.effective_activity_at(), 1_400);
    }

    #[test]
    fn live_legacy_activity_keeps_updated_at_for_untimestamped_progress() {
        let mut st = legacy_terminal_state();
        st.status = RunStatus::Running;
        st.nodes.get_mut("a").unwrap().status = TaskStatus::Running;
        st.nodes.get_mut("a").unwrap().started_at = Some(1_000);

        assert_eq!(st.inferred_activity_at(), 1_000);
        assert_eq!(st.effective_activity_at(), 5_000);
    }

    #[test]
    fn mutation_refreshes_the_trusted_activity_timestamp() {
        let mut initial = state();
        initial.activity_at = Some(10);
        let em = Emitter::new(initial);
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 42;
        })
        .unwrap();
        let snap = em.snapshot();
        assert!(snap.activity_at.unwrap() > 10);
        assert_eq!(snap.activity_at, Some(snap.updated_at));
        assert_eq!(snap.effective_activity_at(), snap.activity_at.unwrap());
    }

    #[test]
    fn legacy_state_without_activity_at_deserializes_as_legacy() {
        let mut legacy = state();
        legacy.activity_at = None;
        let json = serde_json::to_value(legacy).unwrap();
        assert!(!json.as_object().unwrap().contains_key("activity_at"));
        let back: RunState = serde_json::from_value(json).unwrap();
        assert_eq!(back.activity_at, None);
        assert_eq!(back.effective_activity_at(), back.created_at);
    }

    #[test]
    fn completed_only_when_all_done() {
        let mut st = state();
        st.nodes.get_mut("a").unwrap().status = TaskStatus::Done;
        st.recompute_status();
        assert_eq!(
            st.status,
            RunStatus::Created,
            "b still pending → not complete"
        );

        st.nodes.get_mut("b").unwrap().status = TaskStatus::Done;
        st.recompute_status();
        assert_eq!(st.status, RunStatus::Completed);
    }

    #[test]
    fn strict_failure_makes_run_failed() {
        let mut st = state();
        st.nodes.get_mut("a").unwrap().status = TaskStatus::Failed;
        st.nodes.get_mut("b").unwrap().status = TaskStatus::Done;
        st.recompute_status();
        assert_eq!(st.status, RunStatus::Failed);
    }

    #[test]
    fn optional_failure_is_not_a_hard_failure() {
        // `a` optional: its failure must not make the run Failed (degraded).
        let mut st = RunState::new(
            "r".into(),
            "d".into(),
            "d.yml".into(),
            None,
            vec![vec!["a".into(), "b".into()]],
            &[
                ("a".into(), "echo".into(), None, true, vec![]),
                ("b".into(), "echo".into(), None, false, vec![]),
            ],
        );
        st.nodes.get_mut("a").unwrap().status = TaskStatus::Failed;
        st.nodes.get_mut("b").unwrap().status = TaskStatus::Done;
        st.recompute_status();
        assert_eq!(st.status, RunStatus::Completed);
    }

    #[test]
    fn optional_crash_recovered_stale_is_not_a_hard_stop() {
        let mut st = RunState::new(
            "r".into(),
            "d".into(),
            "d.yml".into(),
            None,
            vec![vec!["a".into(), "b".into()]],
            &[
                ("a".into(), "echo".into(), None, true, vec![]),
                ("b".into(), "echo".into(), None, false, vec![]),
            ],
        );
        let a = st.nodes.get_mut("a").unwrap();
        a.status = TaskStatus::Stale;
        a.recovered_at = Some(10);
        st.nodes.get_mut("b").unwrap().status = TaskStatus::Done;
        st.recompute_status();
        assert_eq!(st.status, RunStatus::Completed);

        st.nodes.get_mut("a").unwrap().optional = false;
        st.recompute_status();
        assert_eq!(st.status, RunStatus::Stopped);
    }

    #[test]
    fn running_any_node_marks_run_running() {
        let mut st = state();
        st.nodes.get_mut("a").unwrap().status = TaskStatus::Running;
        st.recompute_status();
        assert_eq!(st.status, RunStatus::Running);
    }

    #[tokio::test]
    async fn emitter_mutates_and_broadcasts_snapshot() {
        let em = Emitter::new(state());
        let mut rx = em.subscribe();
        em.start_execution("a", now_secs());
        let _notice = rx.recv().await.expect("a notice after execution starts");
        let snap = em.snapshot();
        assert_eq!(snap.nodes["a"].status, TaskStatus::Running);
        assert!(
            snap.nodes["a"].started_at.is_some(),
            "started_at stamped on Running"
        );

        em.append_turn("a", Role::Human, "clarify X");
        let _notice = rx.recv().await.expect("a notice after append_turn");
        let snap = em.snapshot();
        assert_eq!(snap.nodes["a"].turns.len(), 1);
        assert_eq!(snap.nodes["a"].turns[0].role, Role::Human);
        assert_eq!(snap.nodes["a"].turns[0].text, "clarify X");
    }

    // The terminal prompt and the engine share this gate. A question streamed
    // while Running must stay open through Supervising into Waiting, or the
    // CLI tears down the prompt and asks again after every child exit.
    #[test]
    fn open_questions_stay_answerable_through_supervision() {
        use TaskStatus::*;
        for status in [Running, Supervising, Waiting] {
            assert!(status.accepts_answers(), "{status:?}");
        }
        for status in [Pending, Queued, Done, Failed, Skipped, Stale, Stopped] {
            assert!(!status.accepts_answers(), "{status:?}");
        }
    }

    #[test]
    fn only_execution_opens_an_attempt_span() {
        let em = Emitter::new(state());
        em.set_status("a", TaskStatus::Queued);
        let queued = em.snapshot();
        assert!(queued.nodes["a"].queued_at.is_some());
        assert_eq!(queued.nodes["a"].started_at, None);
        assert_eq!(queued.nodes["a"].finished_at, None);
        assert!(queued.nodes["a"].attempts.is_empty());

        let now = now_secs();
        em.start_execution("a", now);
        em.end_execution("a", now);
        let supervising = em.snapshot();
        assert_eq!(supervising.nodes["a"].status, TaskStatus::Supervising);
        assert_eq!(supervising.nodes["a"].finished_at, None);
        let attempt = &supervising.nodes["a"].attempts[0];
        assert_eq!(attempt.execution_ended_at, Some(now));
        assert_eq!(attempt.ended_at, None, "verdict still pending");

        em.set_status("a", TaskStatus::Failed);
        let done = em.snapshot();
        let attempt = &done.nodes["a"].attempts[0];
        assert_eq!(attempt.status.as_deref(), Some("failed"));
        assert_eq!(attempt.ended_at, done.nodes["a"].finished_at);
    }

    #[test]
    fn metrics_snapshot_serializes_absent_and_reported_zero_distinctly() {
        let em = Emitter::new(state());
        em.start_execution("a", now_secs().saturating_sub(4));
        em.start_execution("b", now_secs());
        em.mutate(|s| {
            s.nodes.get_mut("b").unwrap().metrics_mut().record_usage(
                "codex",
                Some(TokenUsage::default()),
                Some(0.0),
            );
        })
        .unwrap();
        em.set_status("a", TaskStatus::Done);
        em.set_status("b", TaskStatus::Done);
        let snapshot = em.snapshot();
        let json = serde_json::to_value(&snapshot).unwrap();
        let a = &json["nodes"]["a"]["metrics"];
        assert!(a["secs"].as_u64().unwrap() >= 4);
        assert_eq!(a["attempts"], 1);
        assert_eq!(a["usage_source"], "none");
        assert!(a["tokens"].is_null() && a["cost_usd"].is_null());
        let b = &json["nodes"]["b"]["metrics"];
        assert_eq!(b["tokens"]["input"], 0);
        assert_eq!(b["tokens"]["output"], 0);
        assert_eq!(b["cost_usd"], 0.0);
        assert_eq!(b["usage_source"], "codex");
        let restored: RunState = serde_json::from_value(json).unwrap();
        assert_eq!(restored.nodes["b"].metrics, snapshot.nodes["b"].metrics);
    }

    #[test]
    fn state_roundtrips_through_json() {
        // The same shape feeds state.json and the API — prove it survives.
        let mut st = state();
        st.nodes.get_mut("a").unwrap().status = TaskStatus::Done;
        st.nodes.get_mut("a").unwrap().output = "hello".into();
        st.nodes.get_mut("a").unwrap().session = Some(SessionRef::Codex {
            thread_id: "tid-1".into(),
        });
        let json = serde_json::to_string(&st).unwrap();
        let back: RunState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.nodes["a"].output, "hello");
        assert_eq!(back.status, st.status);
        match back.nodes["a"].session.as_ref().unwrap() {
            SessionRef::Codex { thread_id } => assert_eq!(thread_id, "tid-1"),
            other => panic!("wrong session kind: {other:?}"),
        }
    }

    fn journal_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id(label));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detail_journal_offloads_terminal_payload_and_roundtrips_projection() {
        let dir = journal_temp_dir("detail-journal");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let large = "x".repeat(100_000);

        let _ = em.mutate_node_detail("a", |n| {
            let turn = n.push_turn(Role::Agent, "start");
            n.append_turn_text(turn, "-tail");
            n.push_thought("thinking");
            let tool = n.push_tool_call(ToolCallNode {
                id: "tool-1".into(),
                title: Some("shell".into()),
                kind: None,
                status: Some("running".into()),
                exit_code: None,
                output: String::new(),
                ts: now_secs(),
            });
            n.append_tool_output(tool, "tool bytes");
            n.replace_output(large.clone());
            n.replace_stderr("diagnostic");
        });
        let journal = dir.join("tasks/a/activity.jsonl");
        let before_append = std::fs::metadata(&journal).unwrap().len();
        let extended = format!("{large}+tail");
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output(extended.clone());
        });
        let append_growth = std::fs::metadata(&journal).unwrap().len() - before_append;
        assert!(
            append_growth < 200,
            "a strict output extension appends only its suffix/event framing, grew by {append_growth}"
        );
        em.read(|st| assert_eq!(st.nodes["a"].output, extended));
        let active_projection = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(
            !active_projection.contains("+tail"),
            "even active journaled output stays out of state.json"
        );
        assert!(
            active_projection.len() < 20_000,
            "active projection stays bounded while memory owns the live detail: {} bytes",
            active_projection.len()
        );
        em.set_status("a", TaskStatus::Done);

        em.read(|st| {
            let node = &st.nodes["a"];
            assert!(node.output.is_empty(), "terminal output is evicted");
            assert!(node.turns.is_empty(), "terminal transcript is evicted");
            let meta = node.detail.as_ref().expect("detail metadata");
            assert!(meta.synced);
            assert_eq!(meta.output_bytes, extended.len());
            assert_eq!(meta.turns, 1);
            assert_eq!(meta.thoughts, 1);
            assert_eq!(meta.tool_calls, 1);
        });

        let lines = std::fs::read_to_string(&journal)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(
            lines.len(),
            15,
            "two atomically framed batches: first-generation reset + seven detail events, then one append"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains(r#""op":"batch-start""#))
                .count(),
            2,
            "each mutation has exactly one atomic batch frame"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains(r#""op":"turn-append""#))
                .count(),
            1
        );
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.contains(r#""op":"tool-output-append""#))
                .count(),
            1
        );

        let persisted = em.persistence_snapshot();
        assert!(persisted.nodes["a"].output.is_empty());
        let json = serde_json::to_string(&persisted).unwrap();
        assert!(
            json.len() < 20_000,
            "projected state must stay bounded, got {} bytes",
            json.len()
        );
        assert!(!json.contains(&"x".repeat(1_024)));

        em.read(|st| {
            assert_eq!(
                detail_output_sha256_for_recovery(&dir, &st.nodes["a"]).unwrap(),
                crate::artifacts::sha256_hex(extended.as_bytes()),
                "transcript-chat recovery can hash output without hydrating the transcript"
            );
        });
        let mut restored: RunState = serde_json::from_str(&json).unwrap();
        assert!(restored.nodes["a"].output.is_empty());
        assert_eq!(hydrate_run_details(&mut restored), 1);
        assert_eq!(restored.nodes["a"].output, extended);
        assert_eq!(restored.nodes["a"].turns[0].text, "start-tail");
        assert_eq!(restored.nodes["a"].thoughts[0].text, "thinking");
        assert_eq!(restored.nodes["a"].tool_calls[0].output, "tool bytes");
        assert_eq!(restored.nodes["a"].stderr, "diagnostic");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_inline_detail_migrates_to_journal_without_losing_api_shape() {
        let dir = journal_temp_dir("detail-legacy");
        let mut legacy = state();
        legacy.out_dir = Some(dir.clone());
        let node = legacy.nodes.get_mut("a").unwrap();
        node.status = TaskStatus::Done;
        node.turns.push(Turn {
            role: Role::Agent,
            text: "legacy answer".into(),
            ts: 42,
        });
        node.output = format!("legacy output\n{}TAIL-MARKER", "x".repeat(100_000));
        node.stderr = "legacy diagnostic".into();
        let legacy_json = serde_json::to_string(&legacy).unwrap();
        assert!(!legacy_json.contains(r#""detail""#));

        // The exact pre-v1 JSON shape still deserializes, then migration moves
        // terminal payloads out of authoritative memory and the persistence projection.
        let restored: RunState = serde_json::from_str(&legacy_json).unwrap();
        assert!(restored.nodes["a"].detail.is_none());
        let em = Emitter::new(restored);
        assert!(em.detail_migration_dirty());
        em.read(|st| {
            let node = &st.nodes["a"];
            assert!(node.output.is_empty());
            assert!(node.turns.is_empty());
            assert_eq!(node.detail.as_ref().unwrap().output_bytes, 100_025);
        });
        let full = em.snapshot();
        assert!(full.nodes["a"].output.ends_with("TAIL-MARKER"));
        assert_eq!(full.nodes["a"].turns[0].text, "legacy answer");
        let persisted = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(!persisted.contains("TAIL-MARKER"));
        assert!(
            persisted.len() < 20_000,
            "legacy migration must compact state.json, got {} bytes",
            persisted.len()
        );
        assert!(dir.join("tasks/a/activity.jsonl").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn journal_write_failure_keeps_inline_persistence_fallback() {
        let not_a_dir = journal_temp_dir("detail-io-error").join("file");
        std::fs::write(&not_a_dir, "occupied").unwrap();
        let mut legacy = state();
        legacy.out_dir = Some(not_a_dir.clone());
        let node = legacy.nodes.get_mut("a").unwrap();
        node.status = TaskStatus::Done;
        node.output = "must stay inline".into();

        let em = Emitter::new(legacy);
        assert!(!em.detail_migration_dirty());
        em.read(|st| {
            let node = &st.nodes["a"];
            assert_eq!(node.output, "must stay inline");
            assert!(!node.detail.as_ref().unwrap().synced);
        });
        let persisted = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(
            persisted.contains("must stay inline"),
            "unsynced detail is never dropped from state.json"
        );
        let _ = std::fs::remove_dir_all(not_a_dir.parent().unwrap());
    }

    #[test]
    fn journal_append_failure_falls_back_inline_then_next_mutation_repairs() {
        let dir = journal_temp_dir("detail-repair");
        let journal = dir.join("tasks/a/activity.jsonl");
        std::fs::create_dir_all(&journal).unwrap();
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first");
        });
        em.read(|st| {
            let node = &st.nodes["a"];
            assert_eq!(node.output, "first", "failed appends stay in memory");
            assert!(!node.detail.as_ref().unwrap().synced);
        });
        let inline = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(
            inline.contains("first"),
            "unsynced detail remains inline in the compatibility fallback"
        );

        std::fs::remove_dir(&journal).unwrap();
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output(format!("first-more\n{}REPAIR-TAIL", "x".repeat(1_000)));
        });
        em.read(|st| {
            let node = &st.nodes["a"];
            assert!(node.detail.as_ref().unwrap().synced);
            assert!(node.output.ends_with("REPAIR-TAIL"));
        });
        let projected = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(
            !projected.contains("REPAIR-TAIL"),
            "a successful repair re-anchors the journal and bounded projection"
        );
        let mut restored: RunState = serde_json::from_str(&projected).unwrap();
        assert_eq!(hydrate_run_details(&mut restored), 1);
        assert!(restored.nodes["a"].output.ends_with("REPAIR-TAIL"));
        assert!(
            std::fs::read_to_string(&journal)
                .unwrap()
                .contains(r#""op":"reset""#),
            "the repair starts from a reset snapshot rather than trusting a torn journal"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn direct_legacy_field_edit_is_not_dropped_behind_a_stale_journal() {
        let dir = journal_temp_dir("detail-direct-edit");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("journaled original");
        });
        em.set_status("a", TaskStatus::Done);
        em.read(|st| assert!(st.nodes["a"].output.is_empty()));

        // Recovery/editor code may still use the legacy fields directly. The
        // offload layer must degrade to inline persistence instead of evicting
        // bytes the journal does not contain.
        let direct = format!("direct\n{}DIRECT-TAIL", "d".repeat(1_000));
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().output = direct.clone();
        })
        .unwrap();
        em.read(|st| {
            let node = &st.nodes["a"];
            assert_eq!(node.output, direct);
            assert!(!node.detail.as_ref().unwrap().synced);
        });
        let inline = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(inline.contains("DIRECT-TAIL"));

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output(format!("{direct}\nrepaired"));
        });
        let projected = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(!projected.contains("DIRECT-TAIL"));
        let mut restored: RunState = serde_json::from_str(&projected).unwrap();
        assert_eq!(hydrate_run_details(&mut restored), 1);
        assert!(restored.nodes["a"].output.ends_with("repaired"));
        assert!(restored.nodes["a"].output.contains("DIRECT-TAIL"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn torn_tail_and_torn_utf8_are_repaired_before_synced_replay() {
        let dir = journal_temp_dir("detail-torn-tail");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        for (id, first) in [("a", "json-first"), ("b", "utf8-first")] {
            let _ = em.mutate_node_detail(id, |n| {
                n.replace_output(first.to_owned());
            });
        }
        let journal_a = dir.join("tasks/a/activity.jsonl");
        let journal_b = dir.join("tasks/b/activity.jsonl");
        // A partial JSON write and a partial UTF-8 sequence are both crash
        // shapes. They sit after the committed boundary and must not make the
        // next good append unreachable.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&journal_a)
            .unwrap()
            .write_all(br#"{"op":"output-append","text":"uncommitted"#)
            .unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(&journal_b)
            .unwrap()
            .write_all(&[b'\n', 0xf0, 0x9f])
            .unwrap();

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("json-first json-second".to_owned());
        });
        let _ = em.mutate_node_detail("b", |n| {
            n.replace_output("utf8-first utf8-second".to_owned());
        });

        for (id, expected) in [
            ("a", "json-first json-second"),
            ("b", "utf8-first utf8-second"),
        ] {
            em.read(|st| {
                let replay = read_detail_journal_replay(&dir, &st.nodes[id]).unwrap();
                assert_eq!(replay.detail.output, expected, "{id} replay");
                assert!(
                    !replay.unanchored,
                    "{id}: repair reset re-anchors replay after the torn bytes"
                );
                assert!(replay.corrupt_lines >= 1, "{id}: torn bytes diagnosed");
            });
        }
        let projected = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        let mut restored: RunState = serde_json::from_str(&projected).unwrap();
        hydrate_run_details(&mut restored);
        assert_eq!(restored.nodes["a"].output, "json-first json-second");
        assert_eq!(restored.nodes["b"].output, "utf8-first utf8-second");
        // A restart starts from the compact projection plus the repaired
        // journal; no second migration or rewrite is needed.
        let restored: RunState = serde_json::from_str(&projected).unwrap();
        let restarted = Emitter::new(restored);
        assert!(!restarted.detail_migration_dirty());
        let full = restarted.snapshot();
        assert_eq!(full.nodes["a"].output, "json-first json-second");
        assert_eq!(full.nodes["b"].output, "utf8-first utf8-second");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_unframed_v1_journal_hydrates_and_next_mutation_framed_repairs() {
        let dir = journal_temp_dir("detail-v1-compat");
        let journal = dir.join("tasks/a/activity.jsonl");
        std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
        std::fs::write(
            &journal,
            format!(
                "{}\n",
                serde_json::to_string(&DetailEvent::OutputSet { text: "old".into() }).unwrap()
            ),
        )
        .unwrap();
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        {
            let node = initial.nodes.get_mut("a").unwrap();
            node.status = TaskStatus::Done;
            let mut meta = NodeDetailMeta::new(PathBuf::from("tasks/a/activity.jsonl"));
            meta.schema = 1;
            meta.synced = true;
            meta.output_bytes = 3;
            node.detail = Some(meta);
        }
        let em = Emitter::new(initial);
        assert_eq!(em.snapshot().nodes["a"].output, "old");

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("new".to_owned());
        });
        em.read(|st| {
            let meta = st.nodes["a"].detail.as_ref().unwrap();
            assert_eq!(meta.schema, 2);
            assert!(meta.journal_bytes > 0);
            assert!(meta.batches >= 1);
        });
        let raw = std::fs::read_to_string(&journal).unwrap();
        assert!(raw.contains(r#""op":"batch-start""#));
        assert!(raw.contains(r#""op":"reset""#));
        assert_eq!(em.snapshot().nodes["a"].output, "new");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn batch_payload_is_not_replayed_as_legacy_when_its_start_frame_is_corrupt() {
        let dir = journal_temp_dir("detail-corrupt-batch-start");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let journal = dir.join("tasks/a/activity.jsonl");
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("framed payload".to_owned());
        });

        // If the start marker is damaged, the batch's payload lines must not
        // fall through to the legacy unframed replay path merely because they
        // are valid JSON. The orphan end marker is structural corruption and
        // makes hydration fail closed until a reset generation re-anchors.
        let raw = std::fs::read_to_string(&journal).unwrap();
        assert!(raw.contains(r#""op":"batch-start""#));
        std::fs::write(
            &journal,
            raw.replacen(r#""op":"batch-start""#, r#""op":"batch-stXrt""#, 1),
        )
        .unwrap();
        em.set_status("a", TaskStatus::Done);
        em.read(|st| {
            let replay = read_detail_journal_replay(&dir, &st.nodes["a"]).unwrap();
            assert!(replay.unanchored);
            assert!(replay.corrupt_lines >= 1);
            let mut shell = st.nodes["a"].clone();
            assert!(hydrate_node_detail(&dir, &mut shell).is_err());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn partial_batch_is_discarded_and_next_append_writes_a_reset_snapshot() {
        let dir = journal_temp_dir("detail-partial-batch");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let journal = dir.join("tasks/a/activity.jsonl");

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first".to_owned());
        });
        let first_boundary = em.read(|st| st.nodes["a"].detail.as_ref().unwrap().journal_bytes);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first second".to_owned());
        });
        // Simulate a crash/power failure in the middle of the second batch. In
        // the surviving projection the first batch remains the only committed
        // generation; the extra sixteen bytes are an unpublished torn tail.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&journal)
            .unwrap();
        file.set_len(first_boundary + 16).unwrap();
        drop(file);
        em.mutate_control(|st| {
            let meta = st.nodes.get_mut("a").unwrap().detail.as_mut().unwrap();
            meta.journal_bytes = first_boundary;
            meta.batches = 1;
        });

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first second third".to_owned());
        });
        em.read(|st| {
            let replay = read_detail_journal_replay(&dir, &st.nodes["a"]).unwrap();
            assert_eq!(replay.detail.output, "first second third");
            assert!(!replay.unanchored);
            assert!(replay.corrupt_lines >= 1);
        });
        let raw = std::fs::read_to_string(&journal).unwrap();
        assert!(
            raw.matches(r#""op":"reset""#).count() >= 2,
            "first generation plus repair generation are explicit reset snapshots"
        );
        let projected = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        let restored: RunState = serde_json::from_str(&projected).unwrap();
        let restarted = Emitter::new(restored);
        assert!(!restarted.detail_migration_dirty());
        assert_eq!(restarted.snapshot().nodes["a"].output, "first second third");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unreadable_journal_fails_closed_and_restored_access_recovers_history() {
        let dir = journal_temp_dir("detail-read-failure");
        let journal = dir.join("tasks/a/activity.jsonl");
        let saved = dir.join("tasks/a/activity.saved");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("trusted history".to_owned());
        });
        em.set_status("a", TaskStatus::Done);
        em.read(|st| assert!(st.nodes["a"].output.is_empty()));

        std::fs::rename(&journal, &saved).unwrap();
        let err = em
            .mutate_node_detail("a", |n| {
                n.replace_output("must not be written".to_owned());
            })
            .unwrap_err();
        assert!(matches!(err, DetailMutationError::Hydrate(_)));
        em.read(|st| {
            let node = &st.nodes["a"];
            assert!(
                node.output.is_empty(),
                "a failed hydrate must not fabricate an empty mutable payload"
            );
            assert!(
                node.detail.as_ref().unwrap().synced,
                "the last trustworthy journal reference is retained"
            );
        });

        std::fs::rename(&saved, &journal).unwrap();
        let changed = em
            .mutate_node_detail("a", |n| {
                n.replace_output("trusted history restored".to_owned());
            })
            .unwrap();
        assert!(changed.is_some());
        let projected = em.persistence_snapshot();
        let mut restored: RunState =
            serde_json::from_str(&serde_json::to_string(&projected).unwrap()).unwrap();
        assert_eq!(hydrate_run_details(&mut restored), 1);
        assert_eq!(restored.nodes["a"].output, "trusted history restored");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn short_committed_journal_hard_fails_before_stale_prefix_repair() {
        let dir = journal_temp_dir("detail-short-boundary");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first".to_owned());
        });
        let first_boundary = em.read(|st| st.nodes["a"].detail.as_ref().unwrap().journal_bytes);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first second".to_owned());
        });
        em.set_status("a", TaskStatus::Done);
        let journal = dir.join("tasks/a/activity.jsonl");
        std::fs::File::options()
            .write(true)
            .open(&journal)
            .unwrap()
            .set_len(first_boundary)
            .unwrap();

        let mut projected = em.persistence_snapshot().nodes["a"].clone();
        let err = hydrate_node_detail(&dir, &mut projected).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
        let len_before = std::fs::metadata(&journal).unwrap().len();
        let err = em
            .mutate_node_detail("a", |n| {
                n.replace_output("must not be written".to_owned());
            })
            .unwrap_err();
        assert!(matches!(err, DetailMutationError::Hydrate(_)));
        assert_eq!(std::fs::metadata(&journal).unwrap().len(), len_before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn short_committed_journal_fails_before_active_memory_repair() {
        let dir = journal_temp_dir("detail-short-active-repair");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first".to_owned());
        });
        let first_boundary = em.read(|st| st.nodes["a"].detail.as_ref().unwrap().journal_bytes);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("first second".to_owned());
        });
        let journal = dir.join("tasks/a/activity.jsonl");
        std::fs::File::options()
            .write(true)
            .open(&journal)
            .unwrap()
            .set_len(first_boundary)
            .unwrap();
        let len_before = std::fs::metadata(&journal).unwrap().len();

        let err = em
            .mutate_node_detail("a", |n| {
                n.replace_output("must not be written".to_owned());
            })
            .unwrap_err();
        assert!(matches!(err, DetailMutationError::Validate(_)));
        em.read(|st| {
            assert_eq!(st.nodes["a"].output, "first second");
        });
        assert_eq!(std::fs::metadata(&journal).unwrap().len(), len_before);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn in_place_committed_corruption_forces_reset_before_dependent_append() {
        let dir = journal_temp_dir("detail-inplace-corruption");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("base".to_owned());
        });
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("base steady".to_owned());
        });
        assert_eq!(
            em.detail_journal_full_validation_count(),
            0,
            "steady-state streaming must reuse the incrementally trusted journal boundary"
        );
        let journal = dir.join("tasks/a/activity.jsonl");
        let raw = std::fs::read_to_string(&journal).unwrap();
        std::fs::write(
            &journal,
            raw.replacen(r#""op":"batch-start""#, r#""op":"batch-stxrt""#, 1),
        )
        .unwrap();

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("base+".to_owned());
        });
        assert_eq!(
            em.detail_journal_full_validation_count(),
            1,
            "a changed journal fingerprint falls back to full committed-prefix validation"
        );
        em.read(|st| {
            let node = &st.nodes["a"];
            let replay = read_detail_journal_replay(&dir, node).unwrap();
            assert!(
                !replay.unanchored,
                "repair reset must re-anchor the committed journal"
            );
            assert_eq!(replay.detail.output, "base+");
            assert!(node.detail.as_ref().unwrap().synced);
        });
        let raw = std::fs::read_to_string(&journal).unwrap();
        assert!(
            raw.matches(r#""op":"reset""#).count() >= 2,
            "the dependent append was replaced by a full reset repair"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unreadable_offloaded_detail_fails_legacy_mutation_before_closure() {
        let dir = journal_temp_dir("detail-legacy-hydrate-failure");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.push_turn(Role::Agent, "turn evidence");
            n.replace_output("old output".to_owned());
            n.replace_stderr("stderr evidence".to_owned());
        });
        em.set_status("a", TaskStatus::Done);
        em.read(|st| {
            assert!(detail_is_offloaded(&st.nodes["a"]));
        });
        let journal = dir.join("tasks/a/activity.jsonl");
        std::fs::remove_file(&journal).unwrap();
        let rev_before = em.read(|st| st.rev);

        let err = em
            .mutate(|st| {
                st.nodes.get_mut("a").unwrap().output = "must not be written".into();
            })
            .unwrap_err();
        assert!(matches!(err, DetailMutationError::Hydrate(_)));
        em.read(|st| {
            assert_eq!(
                st.rev, rev_before,
                "failed hydration must not mint a revision"
            );
            assert!(
                st.nodes["a"].output.is_empty(),
                "the compact shell remains untouched; the closure never ran"
            );
            assert!(
                st.nodes["a"].detail.as_ref().unwrap().synced,
                "the last trusted journal metadata is not overwritten by a partial shell"
            );
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn post_eviction_direct_edit_restores_sibling_channels_before_repair() {
        let dir = journal_temp_dir("detail-post-eviction-edit");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.push_turn(Role::Agent, "turn evidence");
            n.push_thought("thought evidence");
            n.push_tool_call(ToolCallNode {
                id: "tool-1".into(),
                title: Some("shell".into()),
                kind: None,
                status: Some("done".into()),
                exit_code: Some(0),
                output: "tool evidence".into(),
                ts: 1,
            });
            n.replace_output("old output".to_owned());
            n.replace_stderr("stderr evidence".to_owned());
        });
        em.set_status("a", TaskStatus::Done);
        em.read(|st| {
            assert!(detail_is_offloaded(&st.nodes["a"]));
        });

        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().output = "edited output".into();
        })
        .unwrap();
        let full = em.snapshot();
        let node = &full.nodes["a"];
        assert_eq!(node.output, "edited output");
        assert_eq!(node.turns[0].text, "turn evidence");
        assert_eq!(node.thoughts[0].text, "thought evidence");
        assert_eq!(node.tool_calls[0].output, "tool evidence");
        assert_eq!(node.stderr, "stderr evidence");

        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().output.clear();
        })
        .unwrap();
        let cleared = em.snapshot();
        assert_eq!(cleared.nodes["a"].output, "");
        assert_eq!(cleared.nodes["a"].turns[0].text, "turn evidence");
        assert_eq!(cleared.nodes["a"].stderr, "stderr evidence");
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().output = "edited output".into();
        })
        .unwrap();

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_stderr("stderr evidence repaired".to_owned());
        });
        let repaired = em.snapshot();
        let node = &repaired.nodes["a"];
        assert_eq!(node.output, "edited output");
        assert_eq!(node.turns[0].text, "turn evidence");
        assert_eq!(node.thoughts[0].text, "thought evidence");
        assert_eq!(node.tool_calls[0].output, "tool evidence");
        assert_eq!(node.stderr, "stderr evidence repaired");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn multi_node_validation_failure_applies_no_detail_or_control_mutation() {
        let dir = journal_temp_dir("detail-multi-prevalidate");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("a-base".to_owned());
        });
        let _ = em.mutate_node_detail("b", |n| {
            n.replace_output("b-first".to_owned());
        });
        let first_boundary = em.read(|st| st.nodes["b"].detail.as_ref().unwrap().journal_bytes);
        let _ = em.mutate_node_detail("b", |n| {
            n.replace_output("b-second".to_owned());
        });
        let journal = dir.join("tasks/b/activity.jsonl");
        std::fs::File::options()
            .write(true)
            .open(&journal)
            .unwrap()
            .set_len(first_boundary)
            .unwrap();

        let mut detail_ran = false;
        let mut control_ran = false;
        let ids = vec!["a".to_owned(), "b".to_owned()];
        let err = em
            .mutate_nodes_detail_with_state(
                &ids,
                |id, ops| {
                    detail_ran = true;
                    ops.replace_output(format!("{id}-must-not-commit"));
                },
                |_| control_ran = true,
            )
            .unwrap_err();
        assert!(matches!(err, DetailMutationError::Validate(_)));
        assert!(!detail_ran, "validation precedes every detail closure");
        assert!(!control_ran, "validation precedes the shared control hook");
        em.read(|st| {
            assert_eq!(st.nodes["a"].output, "a-base");
            assert_eq!(st.nodes["b"].output, "b-second");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn channel_filtered_replay_does_not_decode_large_raw_tool_payloads() {
        let dir = journal_temp_dir("detail-channel-decode");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let large_tool = format!("{}TOOL-TAIL", "x".repeat(2 * 1024 * 1024));
        let _ = em.mutate_node_detail("a", |n| {
            n.push_tool_call(ToolCallNode {
                id: "tool-large".into(),
                title: Some("shell".into()),
                kind: None,
                status: Some("done".into()),
                exit_code: Some(0),
                output: large_tool,
                ts: 1,
            });
            n.push_thought(format!("{}THOUGHT-TAIL", "t".repeat(1024 * 1024)));
            n.replace_output("wanted output".to_owned());
        });
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("wanted output plus".to_owned());
        });
        em.set_status("a", TaskStatus::Done);

        let journal = dir.join("tasks/a/activity.jsonl");
        let index = dir.join("tasks/a/activity.index");
        let boundary = em.read(|st| st.nodes["a"].detail.as_ref().unwrap().journal_bytes);
        assert!(
            std::fs::metadata(&index).unwrap().len() < 8 * 1024,
            "the channel index stays small even for multi-MiB payload lines"
        );
        let replay = replay_detail_journal_indexed(&journal, &index, boundary, |op| {
            DetailChannels::UI_DETAIL.wants_op(op)
        })
        .unwrap()
        .expect("append-side channel index is usable");
        assert!(!replay.unanchored);
        assert!(replay.indexed);
        assert_eq!(replay.detail.output, "wanted output plus");
        assert!(replay.detail.tool_calls.is_empty());
        assert!(replay.detail.thoughts.is_empty());
        assert!(
            replay.skipped_channel_events >= 2,
            "large thought/tool payload events were skipped before full DetailEvent decoding"
        );
        assert!(
            replay.skipped_channel_bytes >= 2 * 1024 * 1024,
            "the excluded bytes were skipped from the channel index without reading their payloads"
        );

        // A frameless sidecar batch must not reclassify framed schema-2 events
        // as legacy unframed lines; reject the hint and use sequential replay.
        let first_index_line = std::fs::read_to_string(&index)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_owned();
        let mut frameless: serde_json::Value = serde_json::from_str(&first_index_line).unwrap();
        frameless["records"].as_array_mut().unwrap().remove(0);
        std::fs::write(&index, format!("{frameless}\n")).unwrap();
        assert!(
            replay_detail_journal_indexed(&journal, &index, boundary, |op| {
                DetailChannels::UI_DETAIL.wants_op(op)
            })
            .unwrap()
            .is_none()
        );

        // The sidecar is only a performance hint. Corrupting it must not lose
        // the authoritative journal or change the lazy channel response.
        std::fs::write(&index, b"not an index\n").unwrap();
        em.read(|st| {
            let detail =
                read_detail_journal_channels(&dir, &st.nodes["a"], DetailChannels::UI_DETAIL)
                    .unwrap();
            assert_eq!(detail.output, "wanted output plus");
            assert!(detail.tool_calls.is_empty());
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reused_node_id_starts_a_new_journal_generation() {
        let dir = journal_temp_dir("detail-node-reuse");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.push_turn(Role::Agent, "old-turn-1");
            n.push_turn(Role::Agent, "old-turn-2");
            n.replace_output("old-output".to_owned());
        });

        // Graph editing may remove a node and later add another task with the
        // same id. Its first detail mutation is a generation boundary even
        // though the deterministic journal path still contains the old evidence.
        em.mutate(|st| {
            st.nodes.remove("a");
            st.nodes
                .insert("a".into(), TaskNode::new("a", "echo", None, false, vec![]));
        })
        .unwrap();
        let _ = em.mutate_node_detail("a", |n| {
            n.push_turn(Role::Agent, "new-turn");
            n.replace_output("new-output".to_owned());
        });

        em.read(|st| {
            let detail = read_detail_journal(&dir, &st.nodes["a"]).unwrap();
            assert_eq!(detail.turns.len(), 1);
            assert_eq!(detail.turns[0].text, "new-turn");
            assert_eq!(detail.output, "new-output");
        });
        let raw = std::fs::read_to_string(dir.join("tasks/a/activity.jsonl")).unwrap();
        assert!(
            raw.contains("old-turn-1"),
            "old evidence remains append-only in the journal"
        );
        assert!(raw.matches(r#""op":"reset""#).count() >= 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn direct_equal_length_edit_outside_version_samples_is_detected_exactly() {
        let dir = journal_temp_dir("detail-hidden-direct-edit");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let original = "a".repeat(4_096);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output(original.clone());
        });

        // Offset 1024 is outside the first/last/middle sample windows used by
        // the compact UI version hash, and the edit keeps the exact byte length.
        // Exact ownership auditing must still see it while the pre-edit payload
        // is inline; otherwise terminal eviction would drop the new byte behind
        // the stale journal.
        let mut edited = original.into_bytes();
        edited[1024] = b'b';
        let edited = String::from_utf8(edited).unwrap();
        let version_before = em.read(|st| {
            compact_node_json(st, &st.nodes["a"])["detail_version"]
                .as_str()
                .unwrap()
                .to_owned()
        });
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().output = edited.clone();
        })
        .unwrap();
        em.read(|st| {
            let version_after = compact_node_json(st, &st.nodes["a"])["detail_version"]
                .as_str()
                .unwrap()
                .to_owned();
            assert_ne!(
                version_before, version_after,
                "even a sampled-hash collision must invalidate lazy detail clients"
            );
        });
        em.set_status("a", TaskStatus::Done);
        em.read(|st| {
            let node = &st.nodes["a"];
            assert_eq!(node.output, edited);
            assert!(!node.detail.as_ref().unwrap().synced);
        });
        let projected = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(
            projected.contains(&edited),
            "the hidden direct byte remains in the inline correctness fallback"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn journal_reads_stop_at_the_last_committed_boundary() {
        let dir = journal_temp_dir("detail-read-boundary");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let journal = dir.join("tasks/a/activity.jsonl");
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("committed".to_owned());
        });

        // A concurrently written but not yet published batch is physically valid
        // JSONL. Snapshots must still use the byte boundary pinned in the state
        // revision they cloned, rather than whichever bytes exist when replay
        // gets scheduled.
        let batch = [
            serde_json::to_string(&DetailEvent::BatchStart { id: 99, count: 2 }).unwrap(),
            serde_json::to_string(&DetailEvent::Reset).unwrap(),
            serde_json::to_string(&DetailEvent::OutputSet {
                text: "uncommitted".into(),
            })
            .unwrap(),
            serde_json::to_string(&DetailEvent::BatchEnd { id: 99, count: 2 }).unwrap(),
        ]
        .join("\n");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap()
            .write_all(format!("\n{batch}\n\n").as_bytes())
            .unwrap();
        assert_eq!(em.snapshot().nodes["a"].output, "committed");

        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("committed next".to_owned());
        });
        assert_eq!(em.snapshot().nodes["a"].output, "committed next");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn direct_edit_of_existing_tool_output_and_thought_is_roundtripped() {
        let dir = journal_temp_dir("detail-direct-tool-edit");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.push_thought("old thought");
            n.push_tool_call(ToolCallNode {
                id: "tool-1".into(),
                title: Some("shell".into()),
                kind: None,
                status: Some("done".into()),
                exit_code: Some(0),
                output: "old tool output".into(),
                ts: 1,
            });
        });
        // The legacy whole-state mutation API remains supported for editor and
        // recovery code. Mutating existing raw ACP records before terminal
        // eviction must not be hidden behind count-only or sampled journal
        // ownership checks once the task is later evicted.
        em.mutate(|st| {
            let node = st.nodes.get_mut("a").unwrap();
            node.thoughts[0].text = "new thought".into();
            node.tool_calls[0].output = "new tool output".into();
        })
        .unwrap();
        em.set_status("a", TaskStatus::Done);
        em.read(|st| {
            let node = &st.nodes["a"];
            assert_eq!(node.thoughts[0].text, "new thought");
            assert_eq!(node.tool_calls[0].output, "new tool output");
            assert!(!node.detail.as_ref().unwrap().synced);
        });
        let full = em.snapshot();
        assert_eq!(full.nodes["a"].thoughts[0].text, "new thought");
        assert_eq!(full.nodes["a"].tool_calls[0].output, "new tool output");
        let projected = serde_json::to_string(&em.persistence_snapshot()).unwrap();
        assert!(projected.contains("new thought"));
        assert!(projected.contains("new tool output"));

        // The next ordinary journaled write re-anchors the complete post-edit
        // payload, after which terminal eviction is safe again.
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_stderr("repair trigger".to_owned());
        });
        em.read(|st| {
            let node = &st.nodes["a"];
            assert!(node.thoughts.is_empty());
            assert!(node.tool_calls.is_empty());
            assert!(node.detail.as_ref().unwrap().synced);
        });
        let full = em.snapshot();
        assert_eq!(full.nodes["a"].thoughts[0].text, "new thought");
        assert_eq!(full.nodes["a"].tool_calls[0].output, "new tool output");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_eviction_drops_string_and_vec_capacity() {
        let dir = journal_temp_dir("detail-capacity-live");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("o".repeat(4 * 1024 * 1024));
            n.replace_stderr("e".repeat(2 * 1024 * 1024));
            n.push_turn(Role::Agent, "large transcript");
        });
        em.set_status("a", TaskStatus::Done);
        em.read(|st| {
            let node = &st.nodes["a"];
            assert_eq!(node.output.capacity(), 0);
            assert_eq!(node.stderr.capacity(), 0);
            assert_eq!(node.turns.capacity(), 0);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_terminal_migration_drops_string_and_vec_capacity() {
        let dir = journal_temp_dir("detail-capacity-legacy");
        let mut legacy = state();
        legacy.out_dir = Some(dir.clone());
        let node = legacy.nodes.get_mut("a").unwrap();
        node.status = TaskStatus::Done;
        node.output = "o".repeat(4 * 1024 * 1024);
        node.stderr = "e".repeat(2 * 1024 * 1024);
        node.turns.push(Turn {
            role: Role::Agent,
            text: "large transcript".into(),
            ts: 1,
        });
        let em = Emitter::new(legacy);
        em.read(|st| {
            let node = &st.nodes["a"];
            assert_eq!(node.output.capacity(), 0);
            assert_eq!(node.stderr.capacity(), 0);
            assert_eq!(node.turns.capacity(), 0);
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn selective_snapshot_hydrates_only_requested_node_payloads() {
        let dir = journal_temp_dir("detail-selective-snapshot");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        for id in ["a", "b"] {
            let _ = em.mutate_node_detail(id, |n| {
                n.replace_output(format!("output-{id}"));
            });
            em.set_status(id, TaskStatus::Done);
        }
        let snap = em.snapshot_hydrating(["a"]);
        assert_eq!(snap.nodes["a"].output, "output-a");
        assert!(
            snap.nodes["b"].output.is_empty(),
            "the neighbouring terminal journal is neither read nor materialized"
        );
        assert_eq!(snap.nodes["b"].detail.as_ref().unwrap().output_bytes, 8);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn selective_snapshot_keeps_memory_resident_detail_when_the_journal_is_damaged() {
        let dir = journal_temp_dir("detail-selective-memory-fallback");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let journal = dir.join("tasks/a/activity.jsonl");
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("memory-resident".to_owned());
        });
        // While a node is active its bytes are authoritative in memory as well
        // as in the journal. Selective reads must copy those requested bytes
        // instead of projecting them away and then depending on a disk re-read.
        let raw = std::fs::read_to_string(&journal).unwrap();
        std::fs::write(
            &journal,
            raw.replacen(r#""op":"batch-start""#, r#""op":"batch-stXrt""#, 1),
        )
        .unwrap();
        let snap = em.snapshot_hydrating(["a"]);
        assert_eq!(snap.nodes["a"].output, "memory-resident");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_shutdown_noop_does_not_hydrate_or_publish_a_revision() {
        let dir = journal_temp_dir("detail-shutdown-noop");
        let journal = dir.join("tasks/a/activity.jsonl");
        let saved = dir.join("tasks/a/activity.saved");
        let mut initial = state();
        initial.out_dir = Some(dir.clone());
        let em = Emitter::new(initial);
        let _ = em.mutate_node_detail("a", |n| {
            n.replace_output("terminal".to_owned());
        });
        em.set_status("a", TaskStatus::Done);
        let before = em.persistence_snapshot().rev;
        std::fs::rename(&journal, &saved).unwrap();
        let changed = em
            .mutate_node_detail_if_changed("a", |n| {
                if n.status.is_terminal() {
                    return false;
                }
                n.replace_stderr("must not run".to_owned());
                true
            })
            .unwrap();
        assert!(!changed);
        assert_eq!(
            em.persistence_snapshot().rev,
            before,
            "a worker that won the terminal race first causes no shutdown revision"
        );
        std::fs::rename(&saved, &journal).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_devin_and_opencode_sessions_decode_to_canonical_acp() {
        let devin: SessionRef = serde_json::from_value(serde_json::json!({
            "kind": "devin",
            "id": "showy-redcurrant"
        }))
        .unwrap();
        assert!(matches!(
            devin,
            SessionRef::Acp { ref harness, ref id }
                if harness == "devin" && id == "showy-redcurrant"
        ));

        let opencode: SessionRef = serde_json::from_value(serde_json::json!({
            "kind": "opencode",
            "session_id": "ses_legacy"
        }))
        .unwrap();
        assert!(matches!(
            opencode,
            SessionRef::Acp { ref harness, ref id }
                if harness == "opencode" && id == "ses_legacy"
        ));

        let canonical = serde_json::to_value(&opencode).unwrap();
        assert_eq!(
            canonical,
            serde_json::json!({
                "kind": "acp",
                "harness": "opencode",
                "id": "ses_legacy"
            })
        );
    }

    #[test]
    fn full_state_json_accepts_legacy_acp_session_shapes() {
        let mut st = state();
        st.nodes.get_mut("a").unwrap().session = Some(SessionRef::Acp {
            harness: "devin".into(),
            id: "d1".into(),
        });
        st.nodes.get_mut("b").unwrap().session = Some(SessionRef::Acp {
            harness: "opencode".into(),
            id: "ses_1".into(),
        });
        let mut json = serde_json::to_value(&st).unwrap();
        json["nodes"]["a"]["session"] = serde_json::json!({"kind":"devin","id":"d1"});
        json["nodes"]["b"]["session"] = serde_json::json!({"kind":"opencode","session_id":"ses_1"});

        let back: RunState = serde_json::from_value(json).unwrap();
        assert!(matches!(
            back.nodes["a"].session,
            Some(SessionRef::Acp { ref harness, ref id }) if harness == "devin" && id == "d1"
        ));
        assert!(matches!(
            back.nodes["b"].session,
            Some(SessionRef::Acp { ref harness, ref id }) if harness == "opencode" && id == "ses_1"
        ));

        // Blank ids are tolerated while loading old state, but connector
        // resume planning rejects them before a process is spawned.
        let blank: SessionRef = serde_json::from_value(serde_json::json!({
            "kind": "acp",
            "harness": "opencode",
            "id": ""
        }))
        .unwrap();
        assert!(matches!(blank, SessionRef::Acp { ref id, .. } if id.is_empty()));
    }

    #[test]
    fn pending_action_roundtrips_and_holds_run_running() {
        let mut st = state();
        st.nodes.get_mut("a").unwrap().status = TaskStatus::Done;
        st.nodes.get_mut("b").unwrap().status = TaskStatus::Done;
        let action = PendingAction {
            id: "act-1".into(),
            status: PendingActionStatus::Pending,
            requested_by: "a".into(),
            reason: Some("approve spawn".into()),
            created_at: 10,
            resolved_at: None,
            resolution: None,
            payload: PendingActionKind::Spawn {
                task: Box::new(crate::config::Task {
                    role: None,
                    read_only: false,
                    id: "reviewer".into(),
                    harness: "echo".into(),
                    model: None,
                    in_field: "review".into(),
                    out: None,
                    depends_on: vec!["a".into()],
                    allow_missing: vec![],
                    failover: None,
                    spawned_by: Some("a".into()),
                    reviews: Some("a".into()),
                    continues: None,
                    optional: false,
                    cwd: None,
                    env: Default::default(),
                    args: vec![],
                    timeout_secs: None,
                    pos: None,
                    workspace: None,
                    permission_mode: None,
                    check: None,
                    condition: None,
                    arm: None,
                    runs: vec![],
                    run_conditions: BTreeMap::new(),
                    check_repeats: None,
                    chat: None,
                    watchdog: None,
                    skills: vec![],
                    team_context: None,
                    husky: None,
                    view: None,
                }),
                depth: 1,
                review_round: 1,
                held_downstream: vec!["b".into()],
            },
        };
        st.pending_actions.push(action);
        st.recompute_status();
        assert_eq!(st.status, RunStatus::Running);

        let json = serde_json::to_string(&st).unwrap();
        assert!(json.contains("\"kind\":\"spawn\""), "{json}");
        let mut back: RunState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pending_actions.len(), 1);
        assert_eq!(
            back.pending_actions[0].held_downstream(),
            &["b".to_string()]
        );
        assert_eq!(
            settle_pending_actions(&mut back, PendingActionStatus::Cancelled, "run stopped"),
            1
        );
        back.recompute_status();
        assert_eq!(back.status, RunStatus::Completed);
    }

    #[test]
    fn review_verdict_serializes_machine_readable_findings() {
        let verdict = ReviewVerdict {
            verdict: VerdictKind::ChangesRequested,
            target: "executor".into(),
            summary: Some("needs a fix".into()),
            findings: vec![ReviewFinding {
                severity: FindingSeverity::High,
                message: "close EOF race".into(),
                file: Some("src/runner/acp.rs".into()),
                line: Some(214),
            }],
            reviewer: "reviewer".into(),
            round: 1,
            ts: 42,
            spawned_nodes: vec![],
            pending_action_id: None,
        };
        let value = serde_json::to_value(&verdict).unwrap();
        assert_eq!(value["verdict"], "changes_requested");
        assert_eq!(value["findings"][0]["severity"], "high");
        assert_eq!(value["findings"][0]["line"], 214);
        assert!(
            value.get("spawned_nodes").is_none(),
            "empty lists are omitted: {value}"
        );
        let back: ReviewVerdict = serde_json::from_value(value).unwrap();
        assert_eq!(back, verdict);
    }
    fn escalation_action(reason: Option<&str>) -> PendingAction {
        PendingAction {
            id: "act-1".into(),
            status: PendingActionStatus::Pending,
            requested_by: "reviewer".into(),
            reason: reason.map(str::to_string),
            created_at: 1,
            resolved_at: None,
            resolution: None,
            payload: PendingActionKind::ReviewEscalation {
                reviewer: "reviewer".into(),
                target: "executor".into(),
                round: 1,
                reason: "orchestration timeout budget exhausted".into(),
                verdict: None,
                proposed_tasks: vec![],
                held_downstream: vec![],
            },
        }
    }

    #[test]
    fn escalation_action_serializes_reason_keys_without_collision() {
        let action = escalation_action(Some("operator note"));
        let json = serde_json::to_string(&action).unwrap();
        assert_eq!(
            json.matches("\"reason\"").count(),
            1,
            "exactly one outer reason key: {json}"
        );
        assert!(
            json.contains("\"escalation_reason\":\"orchestration timeout budget exhausted\""),
            "{json}"
        );
        let back: PendingAction = serde_json::from_str(&json).unwrap();
        assert_eq!(back.reason.as_deref(), Some("operator note"));
        match back.payload {
            PendingActionKind::ReviewEscalation { reason, .. } => {
                assert_eq!(reason, "orchestration timeout budget exhausted")
            }
            other => panic!("wrong payload: {other:?}"),
        }
    }

    #[test]
    fn legacy_duplicate_reason_keys_decode_to_outer_and_escalation() {
        // Written by v0.7.x before the fix: outer `reason` first, then the
        // flattened escalation `reason` — serde rejected the whole run.
        let legacy = r#"{
            "id": "act-3",
            "status": "cancelled",
            "requested_by": "review-compact-ui-stream",
            "reason": "orchestration timeout budget exhausted",
            "created_at": 1797579963,
            "resolved_at": 1797580201,
            "resolution": "run interrupted by shutdown",
            "kind": "review-escalation",
            "reviewer": "review-compact-ui-stream",
            "target": "compact-ui-stream",
            "round": 1,
            "reason": "orchestration timeout budget exhausted",
            "verdict": null
        }"#;
        let back: PendingAction = serde_json::from_str(legacy).unwrap();
        assert_eq!(back.id, "act-3");
        assert_eq!(
            back.reason.as_deref(),
            Some("orchestration timeout budget exhausted")
        );
        assert_eq!(
            back.resolution.as_deref(),
            Some("run interrupted by shutdown")
        );
        match back.payload {
            PendingActionKind::ReviewEscalation { reason, round, .. } => {
                assert_eq!(reason, "orchestration timeout budget exhausted");
                assert_eq!(round, 1);
            }
            other => panic!("wrong payload: {other:?}"),
        }
    }

    #[test]
    fn legacy_distinct_duplicate_reasons_keep_their_positions() {
        let legacy = r#"{
            "id": "act-9",
            "status": "pending",
            "requested_by": "reviewer",
            "reason": "outer operator reason",
            "created_at": 5,
            "kind": "review-escalation",
            "reviewer": "reviewer",
            "target": "executor",
            "round": 2,
            "reason": "inner escalation cause"
        }"#;
        let back: PendingAction = serde_json::from_str(legacy).unwrap();
        assert_eq!(back.reason.as_deref(), Some("outer operator reason"));
        match back.payload {
            PendingActionKind::ReviewEscalation { reason, .. } => {
                assert_eq!(reason, "inner escalation cause")
            }
            other => panic!("wrong payload: {other:?}"),
        }
    }

    #[test]
    fn legacy_single_reason_on_escalation_is_the_cause() {
        // The outer reason is skipped when absent, so one `reason` key on a
        // legacy review-escalation entry is the escalation cause.
        let legacy = r#"{
            "id": "act-2",
            "status": "pending",
            "requested_by": "reviewer",
            "created_at": 5,
            "kind": "review-escalation",
            "reviewer": "reviewer",
            "target": "executor",
            "round": 1,
            "reason": "timeout budget exhausted"
        }"#;
        let back: PendingAction = serde_json::from_str(legacy).unwrap();
        assert_eq!(back.reason, None);
        match back.payload {
            PendingActionKind::ReviewEscalation { reason, .. } => {
                assert_eq!(reason, "timeout budget exhausted")
            }
            other => panic!("wrong payload: {other:?}"),
        }
    }

    #[test]
    fn compact_projection_omits_heavy_detail_but_versions_it() {
        let mut st = state();
        st.rev = 41;
        {
            let n = st.nodes.get_mut("a").unwrap();
            n.turns.push(Turn {
                role: Role::Agent,
                text: "transcript-secret".into(),
                ts: 1,
            });
            n.output = format!("{}output-secret", "o".repeat(300));
            n.stderr = format!("{}stderr-secret", "e".repeat(600));
            n.progress.bytes = 123;
            n.proposal = Some(FlowProposal {
                raw: "secret-proposal-yaml".into(),
                hash: "hp".into(),
                valid: true,
                errors: vec![],
                warnings: vec![],
                levels: vec![vec!["a".into()]],
                spec: Some(serde_json::json!({"tasks":[{"id":"secret-spec"}]})),
                preview: None,
                turn: Some(0),
                base: None,
                placed_at: None,
                fix_rounds: 0,
                status: ProposalStatus::Proposed,
                run_id: None,
                ts: 7,
            });
        }
        let compact = compact_state_json(&st, 7);
        let encoded = serde_json::to_string(&compact).unwrap();
        assert!(!encoded.contains("transcript-secret"));
        assert!(!encoded.contains("output-secret"));
        assert!(!encoded.contains("stderr-secret"));
        assert!(!encoded.contains("secret-proposal-yaml"));
        assert!(!encoded.contains("secret-spec"));
        let node = &compact["nodes"]["a"];
        assert!(node.get("turns").is_none());
        assert!(node.get("output").is_none());
        assert!(node.get("stderr").is_none());
        assert_eq!(node["turns_count"], 1);
        assert_eq!(node["output_len"], 313);
        assert_eq!(node["stderr_len"], 613);
        assert_eq!(node["proposal_meta"]["hash"], "hp");
        assert_eq!(node["proposal_meta"]["status"], "proposed");
        assert!(node["proposal_meta"].get("raw").is_none());
        assert!(node["proposal_meta"].get("spec").is_none());
        assert_eq!(compact["rev"], 41);
        let persisted = serde_json::to_string(&st).unwrap();
        assert!(
            !persisted.contains("\"rev\"") && !persisted.contains("detail_epoch"),
            "runtime publication metadata must stay out of state.json compatibility shape"
        );
        let reloaded: RunState = serde_json::from_str(&persisted).unwrap();
        assert_eq!(reloaded.rev, 0);
        assert_eq!(reloaded.nodes["a"].detail_epoch, 0);
        let before = node["detail_version"].as_str().unwrap().to_owned();
        st.nodes.get_mut("a").unwrap().turns.push(Turn {
            role: Role::Human,
            text: "more".into(),
            ts: 2,
        });
        let after = compact_state_json(&st, 7);
        assert_ne!(before, after["nodes"]["a"]["detail_version"]);
    }

    #[test]
    fn detail_epoch_invalidates_only_non_append_rewrites() {
        let mut node = TaskNode::new("a", "echo", None, false, vec![]);
        node.output = "abcdef".into();
        node.stderr = "diag".into();
        let epoch = node.detail_epoch;
        TaskNode::replace_detail_text(
            &mut node.output,
            "abcdef-more".into(),
            &mut node.detail_epoch,
        );
        assert_eq!(
            node.detail_epoch, epoch,
            "a strict append keeps cursors valid"
        );
        node.replace_stderr("prefixed\ndiag".into());
        assert_eq!(
            node.detail_epoch,
            epoch + 1,
            "rewriting existing stderr bytes invalidates lazy cursors"
        );
    }

    #[test]
    fn compact_frame_encoding_is_shared_by_concurrent_readers() {
        let em = Emitter::new(state());
        let mut handles = Vec::new();
        for _ in 0..8 {
            let em = em.clone();
            handles.push(std::thread::spawn(move || em.compact_frame()));
        }
        let frames: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(em.compact_encoding_count(), 1);
        assert!(frames.iter().all(|frame| Arc::ptr_eq(frame, &frames[0])));
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 1;
        })
        .unwrap();
        let mut handles = Vec::new();
        for _ in 0..8 {
            let em = em.clone();
            handles.push(std::thread::spawn(move || em.compact_frame()));
        }
        let next: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        assert_eq!(em.compact_encoding_count(), 2);
        assert!(next.iter().all(|frame| Arc::ptr_eq(frame, &next[0])));
        assert!(!Arc::ptr_eq(&next[0], &frames[0]));
    }

    #[test]
    fn execution_config_mutations_are_urgent_semantic_changes() {
        let em = Emitter::new(state());
        let mut legacy = em.subscribe();

        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 1;
        })
        .unwrap();
        assert!(
            !legacy.try_recv().unwrap().urgent,
            "plain progress stays coalescible"
        );

        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().harness = "probe".into();
        })
        .unwrap();
        assert!(
            legacy.try_recv().unwrap().urgent,
            "harness edits bypass the progress window and flush persistence"
        );
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().model = Some("m".into());
        })
        .unwrap();
        assert!(legacy.try_recv().unwrap().urgent);
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().optional = true;
        })
        .unwrap();
        assert!(legacy.try_recv().unwrap().urgent);
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().permission_mode =
                Some(crate::config::PermissionMode::Plan);
        })
        .unwrap();
        assert!(legacy.try_recv().unwrap().urgent);
        em.mutate(|st| st.flow_path = PathBuf::from("/run-owned/flow.yml"))
            .unwrap();
        assert!(
            legacy.try_recv().unwrap().urgent,
            "switching recovery to the run-owned effective flow must flush promptly"
        );
    }

    #[tokio::test]
    async fn compact_pump_does_not_encode_without_subscribers() {
        let em = Emitter::new(state());
        let mut rx = em.subscribe_compact();
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 1;
        })
        .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
            .await
            .expect("first compact frame")
            .expect("compact channel open");
        assert_eq!(em.compact_encoding_count(), 1);
        drop(rx);
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 2;
        })
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        assert_eq!(
            em.compact_encoding_count(),
            1,
            "a revision with no compact audience is not serialized"
        );
    }

    #[tokio::test]
    async fn compact_frames_coalesce_progress_reuse_encoding_and_keep_urgent_timely() {
        let em = Emitter::new(state());
        let mut legacy = em.subscribe();
        let mut left = em.subscribe_compact();
        let mut right = em.subscribe_compact();

        for i in 1..=20 {
            em.mutate(|st| {
                st.nodes.get_mut("a").unwrap().progress.bytes = i;
            })
            .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        let frame_left = tokio::time::timeout(std::time::Duration::from_secs(1), left.recv())
            .await
            .expect("compact progress frame")
            .expect("compact channel open");
        let frame_right = tokio::time::timeout(std::time::Duration::from_secs(1), right.recv())
            .await
            .expect("compact progress frame")
            .expect("compact channel open");
        assert!(
            Arc::ptr_eq(&frame_left, &frame_right),
            "subscribers of one run reuse the same encoded frame"
        );
        let json: serde_json::Value = serde_json::from_str(&frame_left).unwrap();
        assert_eq!(json["nodes"]["a"]["progress"]["bytes"], 20);
        assert!(
            matches!(left.try_recv(), Err(broadcast::error::TryRecvError::Empty)),
            "twenty progress mutations inside one window produce one compact frame"
        );
        let direct = em.compact_frame();
        assert!(
            Arc::ptr_eq(&frame_left, &direct),
            "a direct compact read reuses the encoding for the same revision"
        );

        while legacy.try_recv().is_ok() {}
        em.mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 21;
        })
        .unwrap();
        let progress_notice = legacy.recv().await.unwrap();
        assert!(!progress_notice.urgent, "plain progress is coalescible");
        let started = std::time::Instant::now();
        em.start_execution("a", now_secs());
        let urgent_notice = legacy.recv().await.unwrap();
        assert!(
            urgent_notice.urgent,
            "status transitions bypass the progress window"
        );
        let urgent_frame = tokio::time::timeout(std::time::Duration::from_millis(200), left.recv())
            .await
            .expect("urgent compact frame before the 250 ms progress window")
            .expect("compact channel open");
        assert!(
            started.elapsed() < std::time::Duration::from_millis(240),
            "urgent frame was delayed: {:?}",
            started.elapsed()
        );
        let urgent_json: serde_json::Value = serde_json::from_str(&urgent_frame).unwrap();
        assert_eq!(urgent_json["nodes"]["a"]["status"], "running");
    }
    /// Synthetic byte-traffic benchmark for the compact browser path. Ignored
    /// in the normal suite because it intentionally simulates one wall-clock
    /// minute of progress traffic; run explicitly with:
    /// `cargo test --locked --lib compact_ui_stream_benchmark_26mb -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "one-minute synthetic traffic benchmark"]
    async fn compact_ui_stream_benchmark_26mb() {
        let mut st = state();
        {
            let n = st.nodes.get_mut("a").unwrap();
            n.status = TaskStatus::Running;
            n.started_at = Some(now_secs());
            n.turns.push(Turn {
                role: Role::Agent,
                text: "x".repeat(13_000_000),
                ts: 1,
            });
            n.tool_calls.push(ToolCallNode {
                id: "tc-large".into(),
                title: Some("large tool history".into()),
                kind: Some("edit".into()),
                status: Some("completed".into()),
                exit_code: Some(0),
                output: "y".repeat(13_000_000),
                ts: 1,
            });
        }
        st.recompute_status();
        let full_json = serde_json::to_string(&st).unwrap();
        let full_len = full_json.len();
        assert!(
            (25_500_000..27_000_000).contains(&full_len),
            "synthetic full frame should be about 26 MB, got {full_len}"
        );
        let em = Emitter::new(st);
        let mut receivers: Vec<_> = (0..5).map(|_| em.subscribe_compact()).collect();
        let initial = em.compact_frame();
        assert_eq!(em.compact_encoding_count(), 1);
        let initial_len = initial.len();
        let compact_node = serde_json::from_str::<serde_json::Value>(&initial).unwrap();
        assert!(compact_node["nodes"]["a"].get("turns").is_none());
        assert!(compact_node["nodes"]["a"].get("tool_calls").is_none());
        assert_eq!(compact_node["nodes"]["a"]["turns_count"], 1);
        assert_eq!(compact_node["nodes"]["a"]["tool_calls_count"], 1);

        const CHANGES: usize = 20 * 60;
        let mut logs: Vec<Vec<Arc<str>>> = vec![Vec::new(); receivers.len()];
        let started = std::time::Instant::now();
        for i in 1..=CHANGES {
            em.mutate(|st| {
                st.nodes.get_mut("a").unwrap().progress.bytes = i;
            })
            .unwrap();
            for (rx, log) in receivers.iter_mut().zip(logs.iter_mut()) {
                while let Ok(frame) = rx.try_recv() {
                    log.push(frame);
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // The final coalescing window closes shortly after the last mutation.
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        for (rx, log) in receivers.iter_mut().zip(logs.iter_mut()) {
            while let Ok(frame) = rx.try_recv() {
                log.push(frame);
            }
        }
        let elapsed = started.elapsed();

        let count = logs[0].len();
        assert!(
            (180..=245).contains(&count),
            "unexpected frame count {count}"
        );
        for log in &logs[1..] {
            assert_eq!(log.len(), count, "every fast tab receives the same frames");
            for (idx, frame) in log.iter().enumerate() {
                assert!(
                    Arc::ptr_eq(frame, &logs[0][idx]),
                    "frame {idx} is not shared across subscribers"
                );
            }
        }
        let progress_body_bytes: usize = logs[0].iter().map(|frame| frame.len()).sum();
        let encodings = em.compact_encoding_count();
        assert_eq!(
            encodings,
            1 + count as u64,
            "initial frame plus one encoding per emitted compact revision"
        );
        let revs: Vec<u64> = logs[0]
            .iter()
            .map(|frame| {
                serde_json::from_str::<serde_json::Value>(frame).unwrap()["rev"]
                    .as_u64()
                    .unwrap()
            })
            .collect();
        assert!(
            revs.windows(2).all(|pair| pair[0] < pair[1]),
            "compact revisions are unique and ordered: {revs:?}"
        );

        // SSE framing is small and deterministic for single-line JSON. These
        // overheads are calculated, while the frame bodies/counts above are measured.
        let legacy_sse_overhead = "event: state\ndata: ".len() + "\n\n".len();
        let compact_sse_overhead = "event: run\ndata: ".len() + "\n\n".len();
        let old_initial_per_subscriber = full_len + (full_len + legacy_sse_overhead);
        // The counter inside every legacy frame grows from one digit to four
        // over the run (2,493 extra bytes per subscriber at 1,200 changes), so
        // the flat multiplication slightly underestimates the legacy cost.
        let counter_growth: usize = (1..=CHANGES).map(|i| i.to_string().len() - 1).sum();
        let old_progress_per_subscriber =
            CHANGES * (full_len + legacy_sse_overhead) + counter_growth;
        let old_total_per_subscriber = old_initial_per_subscriber + old_progress_per_subscriber;
        let new_initial_per_subscriber = initial_len + compact_sse_overhead;
        let new_progress_per_subscriber = progress_body_bytes + count * compact_sse_overhead;
        let new_total_per_subscriber = new_initial_per_subscriber + new_progress_per_subscriber;
        let report = serde_json::json!({
            "synthetic_full_frame_bytes": full_len,
            "compact_initial_frame_bytes": initial_len,
            "progress_changes": CHANGES,
            "elapsed_seconds": elapsed.as_secs_f64(),
            "measured_progress_frames_per_subscriber": count,
            "measured_progress_frame_rate_per_second": count as f64 / elapsed.as_secs_f64(),
            "measured_progress_body_bytes_per_subscriber": progress_body_bytes,
            "measured_new_initial_bytes_per_subscriber": new_initial_per_subscriber,
            "measured_new_progress_bytes_per_subscriber": new_progress_per_subscriber,
            "measured_new_total_bytes_per_subscriber": new_total_per_subscriber,
            "measured_new_total_bytes_five_subscribers": new_total_per_subscriber * 5,
            "measured_compact_encodings_per_run": encodings,
            "calculated_old_initial_bytes_per_subscriber": old_initial_per_subscriber,
            "calculated_old_progress_bytes_per_subscriber": old_progress_per_subscriber,
            "calculated_old_total_bytes_per_subscriber": old_total_per_subscriber,
            "calculated_old_total_bytes_five_subscribers": old_total_per_subscriber * 5,
            "calculated_old_progress_frames_per_subscriber": CHANGES,
            "calculated_old_encodings_one_subscriber": CHANGES + 2,
            "calculated_old_encodings_five_subscribers": (CHANGES + 2) * 5,
            "byte_savings_per_subscriber": 1.0 - (new_total_per_subscriber as f64 / old_total_per_subscriber as f64),
            "byte_savings_five_subscribers": 1.0 - ((new_total_per_subscriber * 5) as f64 / (old_total_per_subscriber * 5) as f64),
        });
        println!("COMPACT_UI_BENCHMARK {report}");
    }
}
