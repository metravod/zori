//! Observable state shared by the terminal and the web console. Each node
//! carries its result, session handle, and transcript. The console persists
//! snapshots to `state.json` and streams them to the browser.
//!
//! Design notes for the MVP:
//!   * Flows are tiny (a handful of nodes), so instead of fine-grained events
//!     we broadcast a whole [`RunState`] snapshot on every mutation. The SSE
//!     layer just forwards the latest snapshot and the SPA re-renders. Cheap,
//!     correct, and it makes the browser a pure function of the state.
//!   * `RunState` is `Serialize`/`Deserialize` so the exact same shape feeds
//!     `GET /api/runs/:id`, the SSE stream, and `state.json` on disk.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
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
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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
    pub verdict: Option<String>,
    pub tokens: Option<TokenUsage>,
    pub cost_usd: Option<f64>,
    pub usage_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_fallback: Option<String>,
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
            verdict: None,
            tokens: None,
            cost_usd: None,
            usage_source: "none".into(),
            workspace_fallback: None,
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

/// One DAG node: its identity, status, session handle, transcript and result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskNode {
    pub id: String,
    pub harness: String,
    pub model: Option<String>,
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
    pub exit_code: Option<i32>,
    pub progress: Progress,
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
            exit_code: None,
            progress: Progress::default(),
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
pub struct RunState {
    /// Stable id: `<flow>-<timestamp>` (also the `zori-runs/` dir name).
    pub run_id: String,
    pub flow_name: String,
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
    /// Latest cumulative USD cost reported by an ACP session, keyed first by
    /// harness and then by session id. Agents such as OpenCode report a
    /// session total rather than a per-turn amount; keeping the baseline here
    /// lets task metrics add only the delta of each new turn, including after
    /// a process restart or a zori reload.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub acp_session_costs: BTreeMap<String, BTreeMap<String, f64>>,
    pub created_at: u64,
    pub updated_at: u64,
}

/// One flow task's metadata as passed to [`RunState::new`]:
/// (id, harness, model, optional, depends_on).
pub type TaskMeta = (String, String, Option<String>, bool, Vec<String>);

impl RunState {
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
            is_chat: false,
            flow_path,
            out_dir,
            status: RunStatus::Created,
            levels,
            nodes,
            orchestration: None,
            pending_actions: Vec::new(),
            messages: Vec::new(),
            acp_session_costs: BTreeMap::new(),
            created_at: now,
            updated_at: now,
        }
    }

    /// Recompute the overall run status from node statuses. A run is `Completed`
    /// only when every node is terminal and no *strict* (non-optional) node
    /// failed or was skipped-by-failure. Optional failures are degraded.
    /// A `Waiting` node keeps the run `Running` while it awaits an answer.
    pub fn recompute_status(&mut self) {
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
                || (n.status == TaskStatus::Stale && n.recovered_at.is_some())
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

/// The shared, observable handle to a run: the authoritative `RunState` behind a
/// lock, plus a broadcast channel carrying whole snapshots for SSE subscribers.
///
/// `Clone` is cheap. The executing task, the axum
/// handlers and the persistence layer all hold clones of the same `Emitter`.
#[derive(Clone)]
pub struct Emitter {
    state: Arc<Mutex<RunState>>,
    tx: broadcast::Sender<RunState>,
    event_handler: Option<Arc<EventHandler>>,
}

impl Emitter {
    /// Start an emitter from an initial state. Capacity is bounded; lagging SSE
    /// subscribers that miss snapshots simply refetch via `GET /api/runs/:id`.
    pub fn new(mut initial: RunState) -> Self {
        for node in initial.nodes.values_mut() {
            node.fill_metrics(now_secs());
        }
        let (tx, _rx) = broadcast::channel(64);
        Emitter {
            state: Arc::new(Mutex::new(initial)),
            tx,
            event_handler: None,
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

    /// The current snapshot (cloned out of the lock).
    pub fn snapshot(&self) -> RunState {
        self.state.lock().unwrap().clone()
    }

    /// Subscribe to snapshots (each SSE client gets one receiver).
    pub fn subscribe(&self) -> broadcast::Receiver<RunState> {
        self.tx.subscribe()
    }

    /// Mutate the state under the lock, stamp `updated_at`, recompute the run
    /// status, then broadcast the fresh snapshot. The closure runs while the
    /// lock is held, so keep it cheap.
    pub fn mutate<F: FnOnce(&mut RunState) -> T, T>(&self, f: F) -> T {
        let mut st = self.state.lock().unwrap();
        let before: Vec<_> = st
            .nodes
            .iter()
            .map(|(id, n)| (id.clone(), n.status, n.questions.len()))
            .collect();
        let result = f(&mut st);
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
            node.fill_metrics(now);
        }
        st.recompute_status();
        st.updated_at = now;
        // A broadcast error only means there are no subscribers right now;
        // the state is still correct and persisted by the caller.
        let _ = self.tx.send(st.clone());
        result
    }

    pub fn set_status(&self, id: &str, status: TaskStatus) {
        self.mutate(|st| {
            if let Some(n) = st.nodes.get_mut(id) {
                n.status = status;
            }
        });
    }

    pub(crate) fn start_execution(&self, id: &str, started_at: u64) {
        let harness = self.mutate(|st| {
            let n = st.nodes.get_mut(id).expect("claimed node");
            n.status = TaskStatus::Running;
            n.started_at = Some(started_at);
            n.attempts.push(AttemptSpan {
                started_at,
                ended_at: None,
                status: None,
                verdict: None,
                queued_at: n.queued_at,
                execution_ended_at: None,
                waiting_ended_at: None,
            });
            n.harness.clone()
        });
        self.emit(RunEvent::Started(id, &harness));
    }

    pub(crate) fn end_execution(&self, id: &str, ended_at: u64) {
        self.mutate(|st| {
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
        self.mutate(|st| {
            if let Some(n) = st.nodes.get_mut(id) {
                n.turns.push(Turn {
                    role,
                    text,
                    ts: now_secs(),
                });
            }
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
        let snap = rx.recv().await.expect("a snapshot after execution starts");
        assert_eq!(snap.nodes["a"].status, TaskStatus::Running);
        assert!(
            snap.nodes["a"].started_at.is_some(),
            "started_at stamped on Running"
        );

        em.append_turn("a", Role::Human, "clarify X");
        let snap = rx.recv().await.expect("a snapshot after append_turn");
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
        });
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
                    id: "reviewer".into(),
                    harness: "echo".into(),
                    model: None,
                    in_field: "review".into(),
                    out: None,
                    depends_on: vec!["a".into()],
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
}
