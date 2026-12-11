//! Generic Agent Client Protocol (ACP) JSON-RPC 2.0 client over stdio.
//!
//! Unlike one-shot stdin/stdout capture, ACP requires a bidirectional line-delimited
//! JSON-RPC pump that keeps child `stdin` open across the lifecycle of a turn:
//! `initialize` → `session/new` or `session/load` → `session/prompt`, while
//! concurrently streaming `session/update` notifications, handling incoming
//! `session/request_permission` requests from the agent, and sending `session/cancel`
//! notifications when a turn is aborted.
//!
//! This module is agent-agnostic and does not depend on any specific harness.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

/// ACP protocol version negotiated during `initialize`.
pub const ACP_PROTOCOL_VERSION: u32 = 1;

/// Client identity sent in `initialize.params.clientInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

impl Default for ClientInfo {
    fn default() -> Self {
        Self {
            name: "zori".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
        }
    }
}

/// Errors produced by [`AcpClient`].
#[derive(Debug)]
pub enum AcpError {
    /// Failed to spawn the child process or perform I/O on stdio.
    Io(std::io::Error),
    /// The agent closed stdout (EOF) before answering an in-flight request.
    UnexpectedEof { method: String },
    /// The agent returned a JSON-RPC error object.
    Rpc {
        method: String,
        code: i64,
        message: String,
        data: Option<Value>,
    },
    /// Failed to serialize a request or deserialize an agent response.
    Protocol { method: String, detail: String },
    /// The outgoing writer channel is closed (pump terminated or [`AcpClient::close`] called).
    Closed,
}

impl fmt::Display for AcpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AcpError::Io(err) => write!(f, "ACP I/O error: {err}"),
            AcpError::UnexpectedEof { method } => {
                write!(
                    f,
                    "ACP agent closed stdout (EOF) before responding to '{method}'"
                )
            }
            AcpError::Rpc {
                method,
                code,
                message,
                ..
            } => write!(f, "ACP RPC error for '{method}' ({code}): {message}"),
            AcpError::Protocol { method, detail } => {
                write!(f, "ACP protocol error for '{method}': {detail}")
            }
            AcpError::Closed => write!(f, "ACP client transport is closed"),
        }
    }
}

impl std::error::Error for AcpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            AcpError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for AcpError {
    fn from(err: std::io::Error) -> Self {
        AcpError::Io(err)
    }
}

// ---------------------------------------------------------------------------
// Lifecycle request/response types
// ---------------------------------------------------------------------------

/// Result of `initialize`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    pub protocol_version: u32,
    #[serde(default)]
    pub agent_capabilities: AgentCapabilities,
    #[serde(default)]
    pub agent_info: Option<AgentInfo>,
    #[serde(default)]
    pub auth_methods: Vec<AuthMethod>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

/// Capabilities advertised by the agent in `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    #[serde(default)]
    pub load_session: bool,
    #[serde(default)]
    pub prompt_capabilities: Option<Value>,
    #[serde(default)]
    pub mcp_capabilities: Option<Value>,
    #[serde(default)]
    pub session_capabilities: Option<Value>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

/// Metadata identifying the agent binary/service.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}

/// Authentication method advertised by the agent.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMethod {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Mode descriptor returned by `session/new` or `session/load`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModeInfo {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Mode state returned by `session/new` or `session/load`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModes {
    #[serde(default)]
    pub current_mode_id: Option<String>,
    #[serde(default)]
    pub available_modes: Vec<ModeInfo>,
}

/// Result of `session/new`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResult {
    pub session_id: String,
    #[serde(default)]
    pub modes: Option<SessionModes>,
    #[serde(default)]
    pub config_options: Vec<Value>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

/// Result of `session/load`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadSessionResult {
    #[serde(default)]
    pub modes: Option<SessionModes>,
    #[serde(default)]
    pub config_options: Vec<Value>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

/// Finds a session config option by id in the loose `configOptions` shape
/// used by ACP agents. The option objects are intentionally kept as values:
/// the surface is still evolving, and unknown fields must round-trip untouched.
pub fn config_option<'a>(options: &'a [Value], id: &str) -> Option<&'a Value> {
    options
        .iter()
        .find(|opt| opt.get("id").and_then(Value::as_str) == Some(id))
}

/// Finds a config option either by exact id or by category (used for
/// OpenCode's `effort`/`thought_level` reasoning option).
pub fn config_option_by_id_or_category<'a>(
    options: &'a [Value],
    id: &str,
    category: &str,
) -> Option<&'a Value> {
    config_option(options, id).or_else(|| {
        options
            .iter()
            .find(|opt| opt.get("category").and_then(Value::as_str) == Some(category))
    })
}

/// Current scalar value of a select config option.
pub fn config_option_current(option: &Value) -> Option<&str> {
    option
        .get("currentValue")
        .or_else(|| option.get("current_value"))
        .or_else(|| option.get("value"))
        .and_then(Value::as_str)
}

/// Values advertised by a select config option. ACP implementations have
/// used `options`, `values`, and `choices`, with entries either objects
/// carrying `value` or plain strings; accept all three representations.
pub fn config_option_values(option: &Value) -> Vec<String> {
    let Some(items) = option
        .get("options")
        .or_else(|| option.get("values"))
        .or_else(|| option.get("choices"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            item.as_str()
                .map(str::to_owned)
                .or_else(|| item.get("value").and_then(Value::as_str).map(str::to_owned))
        })
        .collect()
}

/// Parses the `configOptions` array returned by `session/set_config_option`.
/// The common shape is an object wrapper, but accepting a bare array costs
/// nothing and makes the client tolerant of closely-related ACP implementations.
pub fn config_options_from_value(value: &Value) -> Option<Vec<Value>> {
    if let Some(items) = value.as_array() {
        return Some(items.clone());
    }
    value
        .get("configOptions")
        .or_else(|| value.get("config_options"))
        .and_then(Value::as_array)
        .cloned()
}

/// Why a `session/prompt` turn terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    Cancelled,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Other(String),
}

impl StopReason {
    pub fn as_str(&self) -> &str {
        match self {
            StopReason::EndTurn => "end_turn",
            StopReason::Cancelled => "cancelled",
            StopReason::MaxTokens => "max_tokens",
            StopReason::MaxTurnRequests => "max_turn_requests",
            StopReason::Refusal => "refusal",
            StopReason::Other(s) => s.as_str(),
        }
    }
}

impl Serialize for StopReason {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StopReason {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(match s.as_str() {
            "end_turn" => StopReason::EndTurn,
            "cancelled" => StopReason::Cancelled,
            "max_tokens" => StopReason::MaxTokens,
            "max_turn_requests" => StopReason::MaxTurnRequests,
            "refusal" => StopReason::Refusal,
            _ => StopReason::Other(s),
        })
    }
}

/// Token usage reported in the `session/prompt` response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub thought_tokens: Option<u64>,
    #[serde(default)]
    pub cached_read_tokens: Option<u64>,
    #[serde(default)]
    pub cached_write_tokens: Option<u64>,
}

/// Result of `session/prompt`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResult {
    pub stop_reason: StopReason,
    #[serde(default)]
    pub usage: Option<Usage>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

// ---------------------------------------------------------------------------
// session/update notification types
// ---------------------------------------------------------------------------

/// A single `session/update` notification emitted by the agent.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEvent {
    pub session_id: String,
    pub update: SessionUpdate,
}

/// Content block carried by `agent_message_chunk`, `agent_thought_chunk`, and `user_message_chunk`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct ContentBlock {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl ContentBlock {
    /// Returns the text payload if this block contains text.
    pub fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }
}

/// Lifecycle status of a tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    Other(String),
}

impl ToolCallStatus {
    pub fn as_str(&self) -> &str {
        match self {
            ToolCallStatus::Pending => "pending",
            ToolCallStatus::InProgress => "in_progress",
            ToolCallStatus::Completed => "completed",
            ToolCallStatus::Failed => "failed",
            ToolCallStatus::Other(s) => s.as_str(),
        }
    }
}

impl Serialize for ToolCallStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ToolCallStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(match s.as_str() {
            "pending" => ToolCallStatus::Pending,
            "in_progress" => ToolCallStatus::InProgress,
            "completed" => ToolCallStatus::Completed,
            "failed" => ToolCallStatus::Failed,
            _ => ToolCallStatus::Other(s),
        })
    }
}

/// An item in a tool call's `content` array.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct ToolCallContent {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub content: Option<ContentBlock>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

impl ToolCallContent {
    /// Extracts inline text if this entry wraps a `{"type":"content","content":{"type":"text","text":...}}` block.
    pub fn text(&self) -> Option<&str> {
        self.content.as_ref().and_then(|c| c.text.as_deref())
    }
}

/// Terminal exit metadata extracted from `tool_call_update._meta.terminal_exit`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct TerminalExit {
    #[serde(default)]
    pub terminal_id: Option<String>,
    #[serde(default)]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub signal: Option<String>,
}

/// Payload for `sessionUpdate = "tool_call"` (also embedded in `session/request_permission`).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub tool_call_id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<ToolCallStatus>,
    #[serde(default)]
    pub content: Vec<ToolCallContent>,
    #[serde(default)]
    pub raw_input: Option<Value>,
    #[serde(default)]
    pub raw_output: Option<Value>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

/// Payload for `sessionUpdate = "tool_call_update"`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate {
    pub tool_call_id: String,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub status: Option<ToolCallStatus>,
    pub content: Vec<ToolCallContent>,
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
    pub terminal_exit: Option<TerminalExit>,
    #[serde(rename = "_meta")]
    pub meta: Option<Value>,
}

impl ToolCallUpdate {
    /// Concatenates any inline text blocks from `content`.
    pub fn text_output(&self) -> String {
        let mut out = String::new();
        for item in &self.content {
            if let Some(t) = item.text() {
                out.push_str(t);
            }
        }
        out
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawToolCallUpdate {
    tool_call_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    status: Option<ToolCallStatus>,
    #[serde(default)]
    content: Vec<ToolCallContent>,
    #[serde(default)]
    raw_input: Option<Value>,
    #[serde(default)]
    raw_output: Option<Value>,
    #[serde(rename = "_meta", default)]
    meta: Option<Value>,
}

impl From<RawToolCallUpdate> for ToolCallUpdate {
    fn from(raw: RawToolCallUpdate) -> Self {
        let terminal_exit = raw
            .meta
            .as_ref()
            .and_then(|m| m.get("terminal_exit"))
            .and_then(|v| serde_json::from_value::<TerminalExit>(v.clone()).ok());
        Self {
            tool_call_id: raw.tool_call_id,
            title: raw.title,
            kind: raw.kind,
            status: raw.status,
            content: raw.content,
            raw_input: raw.raw_input,
            raw_output: raw.raw_output,
            terminal_exit,
            meta: raw.meta,
        }
    }
}

/// Payload for `sessionUpdate = "usage_update"`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageUpdate {
    #[serde(default)]
    pub used: Option<u64>,
    #[serde(default)]
    pub size: Option<u64>,
    #[serde(default)]
    pub cost: Option<Value>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

/// A single entry in `sessionUpdate = "plan"`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    pub content: String,
    #[serde(default)]
    pub priority: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

/// Payload for `sessionUpdate = "plan"`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanUpdate {
    #[serde(default)]
    pub entries: Vec<PlanEntry>,
    #[serde(rename = "_meta", default)]
    pub meta: Option<Value>,
}

/// Typed `session/update` notification variants.
///
/// Service updates (`config_option_update`, `current_mode_update`,
/// `available_commands_update`, `session_info_update`) and any unknown future
/// update types fall into [`SessionUpdate::Other`] without failing.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionUpdate {
    AgentMessageChunk {
        content: ContentBlock,
        meta: Option<Value>,
    },
    AgentThoughtChunk {
        content: ContentBlock,
        meta: Option<Value>,
    },
    UserMessageChunk {
        content: ContentBlock,
        meta: Option<Value>,
    },
    ToolCall(ToolCall),
    ToolCallUpdate(ToolCallUpdate),
    UsageUpdate(UsageUpdate),
    Plan(PlanUpdate),
    /// Service updates (`config_option_update`, `current_mode_update`,
    /// `available_commands_update`, `session_info_update`) or any unrecognized kind.
    Other {
        kind: String,
        raw: Value,
    },
}

#[derive(Deserialize)]
struct RawChunkUpdate {
    #[serde(default)]
    content: ContentBlock,
    #[serde(rename = "_meta", default)]
    meta: Option<Value>,
}

impl SessionUpdate {
    /// Parses the `params.update` JSON object into a typed [`SessionUpdate`].
    /// Never fails on unknown or malformed variants: falls back to [`SessionUpdate::Other`].
    pub fn from_value(raw: Value) -> Self {
        let kind = raw
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        match kind.as_str() {
            "agent_message_chunk" => {
                if let Ok(c) = serde_json::from_value::<RawChunkUpdate>(raw.clone()) {
                    return SessionUpdate::AgentMessageChunk {
                        content: c.content,
                        meta: c.meta,
                    };
                }
            }
            "agent_thought_chunk" => {
                if let Ok(c) = serde_json::from_value::<RawChunkUpdate>(raw.clone()) {
                    return SessionUpdate::AgentThoughtChunk {
                        content: c.content,
                        meta: c.meta,
                    };
                }
            }
            "user_message_chunk" => {
                if let Ok(c) = serde_json::from_value::<RawChunkUpdate>(raw.clone()) {
                    return SessionUpdate::UserMessageChunk {
                        content: c.content,
                        meta: c.meta,
                    };
                }
            }
            "tool_call" => {
                if let Ok(tc) = serde_json::from_value::<ToolCall>(raw.clone()) {
                    return SessionUpdate::ToolCall(tc);
                }
            }
            "tool_call_update" => {
                if let Ok(tcu) = serde_json::from_value::<RawToolCallUpdate>(raw.clone()) {
                    return SessionUpdate::ToolCallUpdate(tcu.into());
                }
            }
            "usage_update" => {
                if let Ok(u) = serde_json::from_value::<UsageUpdate>(raw.clone()) {
                    return SessionUpdate::UsageUpdate(u);
                }
            }
            "plan" => {
                if let Ok(p) = serde_json::from_value::<PlanUpdate>(raw.clone()) {
                    return SessionUpdate::Plan(p);
                }
            }
            _ => {}
        }

        SessionUpdate::Other { kind, raw }
    }
}

// ---------------------------------------------------------------------------
// session/request_permission types
// ---------------------------------------------------------------------------

/// Semantic kind of a permission option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    Other(String),
}

impl PermissionOptionKind {
    pub fn as_str(&self) -> &str {
        match self {
            PermissionOptionKind::AllowOnce => "allow_once",
            PermissionOptionKind::AllowAlways => "allow_always",
            PermissionOptionKind::RejectOnce => "reject_once",
            PermissionOptionKind::RejectAlways => "reject_always",
            PermissionOptionKind::Other(s) => s.as_str(),
        }
    }
}

impl Serialize for PermissionOptionKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for PermissionOptionKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(match s.as_str() {
            "allow_once" => PermissionOptionKind::AllowOnce,
            "allow_always" => PermissionOptionKind::AllowAlways,
            "reject_once" => PermissionOptionKind::RejectOnce,
            "reject_always" => PermissionOptionKind::RejectAlways,
            _ => PermissionOptionKind::Other(s),
        })
    }
}

/// One selectable option in `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    #[serde(default)]
    pub name: String,
    pub kind: PermissionOptionKind,
}

/// Incoming `session/request_permission` request from the agent.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub session_id: String,
    pub tool_call: ToolCall,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
}

/// Decision sent back to the agent in response to `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionOutcome {
    Selected { option_id: String },
    Cancelled,
}

impl PermissionOutcome {
    fn to_result_value(&self) -> Value {
        match self {
            PermissionOutcome::Selected { option_id } => json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": option_id,
                }
            }),
            PermissionOutcome::Cancelled => json!({
                "outcome": {
                    "outcome": "cancelled",
                }
            }),
        }
    }
}

/// An incoming `session/request_permission` paired with its one-shot responder.
///
/// If dropped without calling [`respond`](Self::respond), [`select`](Self::select),
/// or [`cancel`](Self::cancel), a `cancelled` outcome is sent automatically so
/// the agent never hangs waiting for a reply.
#[derive(Debug)]
pub struct IncomingPermission {
    pub request: PermissionRequest,
    rpc_id: Value,
    writer: SharedWriter,
    responded: bool,
}

impl IncomingPermission {
    /// Sends the chosen [`PermissionOutcome`] back to the agent.
    pub fn respond(mut self, outcome: PermissionOutcome) -> Result<(), AcpError> {
        self.responded = true;
        send_permission_response(&self.writer, &self.rpc_id, &outcome)
    }

    /// Convenience for `self.respond(PermissionOutcome::Selected { option_id })`.
    pub fn select(self, option_id: impl Into<String>) -> Result<(), AcpError> {
        self.respond(PermissionOutcome::Selected {
            option_id: option_id.into(),
        })
    }

    /// Convenience for `self.respond(PermissionOutcome::Cancelled)`.
    pub fn cancel(self) -> Result<(), AcpError> {
        self.respond(PermissionOutcome::Cancelled)
    }
}

impl Drop for IncomingPermission {
    fn drop(&mut self) {
        if !self.responded {
            let _ =
                send_permission_response(&self.writer, &self.rpc_id, &PermissionOutcome::Cancelled);
        }
    }
}

fn send_permission_response(
    writer: &SharedWriter,
    rpc_id: &Value,
    outcome: &PermissionOutcome,
) -> Result<(), AcpError> {
    let frame = json!({
        "jsonrpc": "2.0",
        "id": rpc_id,
        "result": outcome.to_result_value(),
    });
    writer.send_json(&frame)
}

// ---------------------------------------------------------------------------
// Internal transport state
// ---------------------------------------------------------------------------

struct WriteItem {
    line: String,
    flushed: Option<oneshot::Sender<()>>,
}

#[derive(Clone, Debug)]
struct SharedWriter {
    tx: Arc<StdMutex<Option<mpsc::UnboundedSender<WriteItem>>>>,
}

impl SharedWriter {
    fn new(tx: mpsc::UnboundedSender<WriteItem>) -> Self {
        Self {
            tx: Arc::new(StdMutex::new(Some(tx))),
        }
    }

    fn encode_json(value: &Value) -> Result<String, AcpError> {
        let mut line = serde_json::to_string(value).map_err(|e| AcpError::Protocol {
            method: value
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("response")
                .to_string(),
            detail: e.to_string(),
        })?;
        line.push('\n');
        Ok(line)
    }

    fn send_json(&self, value: &Value) -> Result<(), AcpError> {
        let line = Self::encode_json(value)?;
        let guard = self.tx.lock().unwrap();
        let Some(tx) = guard.as_ref() else {
            return Err(AcpError::Closed);
        };
        tx.send(WriteItem {
            line,
            flushed: None,
        })
        .map_err(|_| AcpError::Closed)
    }

    async fn send_json_flushed(&self, value: &Value) -> Result<(), AcpError> {
        let line = Self::encode_json(value)?;
        let (ack_tx, ack_rx) = oneshot::channel();
        {
            let guard = self.tx.lock().unwrap();
            let Some(tx) = guard.as_ref() else {
                return Err(AcpError::Closed);
            };
            tx.send(WriteItem {
                line,
                flushed: Some(ack_tx),
            })
            .map_err(|_| AcpError::Closed)?;
        }
        ack_rx.await.map_err(|_| AcpError::Closed)
    }

    fn close(&self) {
        let mut guard = self.tx.lock().unwrap();
        *guard = None;
    }
}

struct PendingEntry {
    method: String,
    tx: oneshot::Sender<Result<Value, AcpError>>,
}

#[derive(Default)]
struct PendingState {
    entries: HashMap<u64, PendingEntry>,
    closed: bool,
    close_error: Option<String>,
}

type PendingMap = Arc<StdMutex<PendingState>>;

#[derive(Deserialize)]
struct RpcErrorObject {
    code: i64,
    message: String,
    #[serde(default)]
    data: Option<Value>,
}

// ---------------------------------------------------------------------------
// Public client, events, and cancel handle
// ---------------------------------------------------------------------------

/// Event streams produced by the ACP reader pump.
pub struct AcpEvents {
    /// Typed `session/update` notifications in wire order.
    pub updates: mpsc::UnboundedReceiver<SessionEvent>,
    /// Incoming `session/request_permission` requests from the agent.
    pub permissions: mpsc::UnboundedReceiver<IncomingPermission>,
}

impl AcpEvents {
    /// Spawns a background task that handles every incoming `session/request_permission`
    /// using an async callback, returning the remaining `updates` receiver.
    pub fn with_permission_callback<F, Fut>(
        self,
        mut handler: F,
    ) -> mpsc::UnboundedReceiver<SessionEvent>
    where
        F: FnMut(PermissionRequest) -> Fut + Send + 'static,
        Fut: Future<Output = PermissionOutcome> + Send + 'static,
    {
        let mut perms = self.permissions;
        tokio::spawn(async move {
            while let Some(incoming) = perms.recv().await {
                let outcome = handler(incoming.request.clone()).await;
                let _ = incoming.respond(outcome);
            }
        });
        self.updates
    }
}

/// Cloneable handle that can send `session/cancel` notifications concurrently
/// while `AcpClient::prompt` is awaiting a response.
#[derive(Clone, Debug)]
pub struct AcpCancelHandle {
    writer: SharedWriter,
}

impl AcpCancelHandle {
    /// Sends a `session/cancel` notification for `session_id`.
    pub fn cancel(&self, session_id: &str) -> Result<(), AcpError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {
                "sessionId": session_id,
            }
        });
        self.writer.send_json(&frame)
    }

    /// Sends a `session/cancel` notification and waits until the writer pump
    /// has flushed it to child stdin.
    pub async fn cancel_and_flush(&self, session_id: &str) -> Result<(), AcpError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {
                "sessionId": session_id,
            }
        });
        self.writer.send_json_flushed(&frame).await
    }
}

/// Bidirectional ACP JSON-RPC 2.0 client.
///
/// All request methods take `&self` so callers can issue `cancel()` (or use
/// [`cancel_handle`](Self::cancel_handle)) concurrently while [`prompt`](Self::prompt)
/// is in flight.
pub struct AcpClient {
    writer: SharedWriter,
    pending: PendingMap,
    next_id: AtomicU64,
    client_info: ClientInfo,
}

impl AcpClient {
    /// Attaches an ACP JSON-RPC pump to arbitrary async `stdout` and `stdin` streams.
    ///
    /// This allows callers (such as Zori's runner) to wrap the child's `stdout`
    /// in an activity-observing adapter before handing it to `AcpClient`, and
    /// allows in-memory duplex streams in tests.
    pub fn from_io<R, W>(stdout: R, stdin: W) -> (Self, AcpEvents)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::from_io_with_info(stdout, stdin, ClientInfo::default())
    }

    /// Like [`from_io`](Self::from_io), with custom [`ClientInfo`].
    pub fn from_io_with_info<R, W>(
        stdout: R,
        mut stdin: W,
        client_info: ClientInfo,
    ) -> (Self, AcpEvents)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (write_tx, mut write_rx) = mpsc::unbounded_channel::<WriteItem>();
        let writer = SharedWriter::new(write_tx);
        let pending: PendingMap = Arc::new(StdMutex::new(PendingState::default()));
        let (updates_tx, updates_rx) = mpsc::unbounded_channel();
        let (perms_tx, perms_rx) = mpsc::unbounded_channel();

        // Writer pump: keeps stdin open until the client is closed/dropped.
        let writer_pending = Arc::clone(&pending);
        let writer_handle = writer.clone();
        tokio::spawn(async move {
            while let Some(item) = write_rx.recv().await {
                if let Err(err) = stdin.write_all(item.line.as_bytes()).await {
                    writer_handle.close();
                    fail_all_pending(&writer_pending, Some(err.to_string()));
                    break;
                }
                if let Err(err) = stdin.flush().await {
                    writer_handle.close();
                    fail_all_pending(&writer_pending, Some(err.to_string()));
                    break;
                }
                if let Some(ack) = item.flushed {
                    let _ = ack.send(());
                }
            }
            let _ = stdin.shutdown().await;
        });

        // Reader pump: dispatches responses, notifications, and agent requests.
        // Uses `read_until` into raw bytes so non-UTF-8 noise on stdout does not
        // kill the pump as a bogus EOF.
        let reader_pending = Arc::clone(&pending);
        let reader_writer = writer.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) => {
                        fail_all_pending(&reader_pending, None);
                        break;
                    }
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf);
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                            continue;
                        };
                        dispatch_incoming(
                            msg,
                            &reader_pending,
                            &reader_writer,
                            &updates_tx,
                            &perms_tx,
                        );
                    }
                    Err(err) => {
                        fail_all_pending(&reader_pending, Some(err.to_string()));
                        break;
                    }
                }
            }
        });

        let client = Self {
            writer,
            pending,
            next_id: AtomicU64::new(1),
            client_info,
        };
        let events = AcpEvents {
            updates: updates_rx,
            permissions: perms_rx,
        };
        (client, events)
    }

    /// Spawns a child process with piped `stdin`/`stdout` (and inherited `stderr`
    /// so noisy agents never block on an unread stderr pipe) and attaches
    /// the ACP pump to its `stdin` and `stdout`.
    ///
    /// The returned [`Child`] still owns the OS process handle so
    /// the caller can send signals and await exit status.
    pub fn spawn(
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        env: &[(String, String)],
    ) -> Result<(Self, AcpEvents, Child), AcpError> {
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        crate::auth::scrub_tokio_command(&mut cmd);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::inherit());
        cmd.kill_on_drop(true);

        let mut child = cmd.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| AcpError::Io(std::io::Error::other("child stdin pipe unavailable")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Io(std::io::Error::other("child stdout pipe unavailable")))?;
        let (client, events) = Self::from_io(stdout, stdin);
        Ok((client, events, child))
    }

    /// Returns a cloneable handle for sending `session/cancel` notifications.
    pub fn cancel_handle(&self) -> AcpCancelHandle {
        AcpCancelHandle {
            writer: self.writer.clone(),
        }
    }

    /// Closes the outgoing stdin channel, signaling EOF to the child process.
    pub fn close(&self) {
        self.writer.close();
    }

    /// Sends `initialize`, declaring `fs: { readTextFile: false, writeTextFile: false }`.
    pub async fn initialize(&self) -> Result<InitializeResult, AcpError> {
        let params = json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": false,
                    "writeTextFile": false,
                }
            },
            "clientInfo": {
                "name": self.client_info.name,
                "version": self.client_info.version,
            }
        });
        let val = self.request("initialize", params).await?;
        parse_result("initialize", val)
    }

    /// Sends `session/new` for the given working directory.
    pub async fn new_session(&self, cwd: &Path) -> Result<NewSessionResult, AcpError> {
        let params = json!({
            "cwd": cwd.to_string_lossy(),
            "mcpServers": [],
        });
        let val = self.request("session/new", params).await?;
        parse_result("session/new", val)
    }

    /// Sends `session/load` to resume an existing session in a fresh process.
    ///
    /// Replayed history notifications arrive on `AcpEvents::updates` before this
    /// call resolves.
    pub async fn load_session(
        &self,
        session_id: &str,
        cwd: &Path,
    ) -> Result<LoadSessionResult, AcpError> {
        let params = json!({
            "sessionId": session_id,
            "cwd": cwd.to_string_lossy(),
            "mcpServers": [],
        });
        let val = self.request("session/load", params).await?;
        parse_result("session/load", val)
    }

    /// Sends `session/set_mode` to switch the active permission/execution mode.
    pub async fn set_mode(&self, session_id: &str, mode_id: &str) -> Result<(), AcpError> {
        let params = json!({
            "sessionId": session_id,
            "modeId": mode_id,
        });
        let _ = self.request("session/set_mode", params).await?;
        Ok(())
    }

    /// Sends `session/set_config_option` and returns the refreshed
    /// `configOptions` array when the agent includes one in its result.
    pub async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<Option<Vec<Value>>, AcpError> {
        let params = json!({
            "sessionId": session_id,
            "configId": config_id,
            "value": value,
        });
        let val = self.request("session/set_config_option", params).await?;
        Ok(config_options_from_value(&val))
    }

    /// Sends `session/prompt` with a single text block and awaits the turn result.
    ///
    /// Returns [`AcpError::UnexpectedEof`] if the agent closes stdout without
    /// replying to `session/prompt`.
    pub async fn prompt(&self, session_id: &str, text: &str) -> Result<PromptResult, AcpError> {
        let params = json!({
            "sessionId": session_id,
            "prompt": [
                {
                    "type": "text",
                    "text": text,
                }
            ]
        });
        let val = self.request("session/prompt", params).await?;
        parse_result("session/prompt", val)
    }

    /// Sends a `session/cancel` notification for `session_id`.
    pub fn cancel(&self, session_id: &str) -> Result<(), AcpError> {
        self.cancel_handle().cancel(session_id)
    }

    /// Sends a raw JSON-RPC request and awaits its `result` value.
    async fn request(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.pending.lock().unwrap();
            if state.closed {
                return Err(closed_error(method, state.close_error.as_deref()));
            }
            state.entries.insert(
                id,
                PendingEntry {
                    method: method.to_string(),
                    tx,
                },
            );
        }

        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.writer.send_json(&frame) {
            let mut state = self.pending.lock().unwrap();
            state.entries.remove(&id);
            return Err(err);
        }

        match rx.await {
            Ok(result) => result,
            Err(_) => {
                let state = self.pending.lock().unwrap();
                Err(closed_error(method, state.close_error.as_deref()))
            }
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        self.writer.close();
    }
}

fn closed_error(method: &str, close_error: Option<&str>) -> AcpError {
    match close_error {
        Some(detail) => AcpError::Io(std::io::Error::other(detail.to_string())),
        None => AcpError::UnexpectedEof {
            method: method.to_string(),
        },
    }
}

fn parse_result<T: de::DeserializeOwned>(method: &str, val: Value) -> Result<T, AcpError> {
    serde_json::from_value(val).map_err(|e| AcpError::Protocol {
        method: method.to_string(),
        detail: e.to_string(),
    })
}

fn fail_all_pending(pending: &PendingMap, io_error: Option<String>) {
    let (entries, detail): (Vec<PendingEntry>, Option<String>) = {
        let mut state = pending.lock().unwrap();
        state.closed = true;
        if state.close_error.is_none() {
            state.close_error = io_error;
        }
        let detail = state.close_error.clone();
        let entries = state.entries.drain().map(|(_, v)| v).collect();
        (entries, detail)
    };
    for entry in entries {
        let err = closed_error(&entry.method, detail.as_deref());
        let _ = entry.tx.send(Err(err));
    }
}

fn dispatch_incoming(
    msg: Value,
    pending: &PendingMap,
    writer: &SharedWriter,
    updates_tx: &mpsc::UnboundedSender<SessionEvent>,
    perms_tx: &mpsc::UnboundedSender<IncomingPermission>,
) {
    let has_method = msg.get("method").and_then(Value::as_str);
    // Per JSON-RPC 2.0, any message carrying an `"id"` key (including `null`)
    // with a `"method"` is a request, not a notification.
    let has_id = msg.get("id");

    match (has_method, has_id) {
        // 1. Response to a client->agent request.
        (None, Some(id_val)) => {
            let Some(id) = id_val.as_u64() else {
                return;
            };
            let entry = {
                let mut state = pending.lock().unwrap();
                state.entries.remove(&id)
            };
            let Some(entry) = entry else {
                return;
            };
            if let Some(err_val) = msg.get("error") {
                match serde_json::from_value::<RpcErrorObject>(err_val.clone()) {
                    Ok(rpc) => {
                        let _ = entry.tx.send(Err(AcpError::Rpc {
                            method: entry.method,
                            code: rpc.code,
                            message: rpc.message,
                            data: rpc.data,
                        }));
                    }
                    Err(e) => {
                        let _ = entry.tx.send(Err(AcpError::Protocol {
                            method: entry.method,
                            detail: format!("malformed JSON-RPC error object: {e}"),
                        }));
                    }
                }
            } else if let Some(result_val) = msg.get("result") {
                let _ = entry.tx.send(Ok(result_val.clone()));
            } else {
                let _ = entry.tx.send(Err(AcpError::Protocol {
                    method: entry.method,
                    detail: "JSON-RPC response contained neither 'result' nor 'error'".to_string(),
                }));
            }
        }

        // 2. Incoming request from agent->client (e.g. session/request_permission, fs/*).
        (Some(method), Some(id_val)) => {
            if method == "session/request_permission" {
                let params = msg.get("params").cloned().unwrap_or(Value::Null);
                match serde_json::from_value::<PermissionRequest>(params) {
                    Ok(request) => {
                        let incoming = IncomingPermission {
                            request,
                            rpc_id: id_val.clone(),
                            writer: writer.clone(),
                            responded: false,
                        };
                        if perms_tx.send(incoming).is_err() {
                            // Receiver dropped: Drop on `incoming` sends Cancelled automatically.
                        }
                    }
                    Err(e) => {
                        let err_frame = json!({
                            "jsonrpc": "2.0",
                            "id": id_val,
                            "error": {
                                "code": -32602,
                                "message": format!("invalid session/request_permission params: {e}"),
                            }
                        });
                        let _ = writer.send_json(&err_frame);
                    }
                }
            } else {
                let message = if method.starts_with("fs/") {
                    "client fs capabilities are disabled"
                } else {
                    "method not found"
                };
                let err_frame = json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "error": {
                        "code": -32601,
                        "message": message,
                    }
                });
                let _ = writer.send_json(&err_frame);
            }
        }

        // 3. Incoming notification from agent->client (e.g. session/update).
        (Some(method), None) => {
            if method == "session/update" {
                let Some(params) = msg.get("params") else {
                    return;
                };
                let session_id = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let update_val = params.get("update").cloned().unwrap_or(Value::Null);
                let update = SessionUpdate::from_value(update_val);
                let _ = updates_tx.send(SessionEvent { session_id, update });
            }
        }

        // 4. Malformed frame with neither method nor id: ignore safely.
        (None, None) => {}
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;

    #[tokio::test]
    async fn request_after_eof_returns_immediately_instead_of_hanging() {
        let (agent_stdout_w, client_stdout_r) = tokio::io::duplex(4096);
        let (client_stdin_w, _agent_stdin_r) = tokio::io::duplex(4096);
        let (client, _events) = AcpClient::from_io(client_stdout_r, client_stdin_w);

        // Close agent stdout immediately (EOF).
        drop(agent_stdout_w);
        // Let the reader pump observe EOF and mark the client closed.
        tokio::time::sleep(Duration::from_millis(30)).await;

        let res = tokio::time::timeout(
            Duration::from_secs(1),
            client.new_session(Path::new("/tmp")),
        )
        .await
        .expect("request after EOF must not hang");
        assert!(
            matches!(res, Err(AcpError::UnexpectedEof { ref method }) if method == "session/new"),
            "expected UnexpectedEof, got {res:?}"
        );
    }

    #[tokio::test]
    async fn writer_error_fails_pending_requests() {
        let (_agent_stdout_w, client_stdout_r) = tokio::io::duplex(4096);
        let (client_stdin_w, agent_stdin_r) = tokio::io::duplex(4096);
        let (client, _events) = AcpClient::from_io(client_stdout_r, client_stdin_w);

        // Drop the agent's stdin reader so writes from client fail with BrokenPipe.
        drop(agent_stdin_r);

        let res = tokio::time::timeout(Duration::from_secs(1), client.initialize())
            .await
            .expect("request with broken stdin must not hang");
        assert!(
            matches!(res, Err(AcpError::Io(_)) | Err(AcpError::Closed)),
            "expected Io or Closed error, got {res:?}"
        );
    }

    #[tokio::test]
    async fn invalid_utf8_line_is_skipped_without_killing_pump() {
        let (mut agent_stdout_w, client_stdout_r) = tokio::io::duplex(4096);
        let (client_stdin_w, agent_stdin_r) = tokio::io::duplex(4096);
        let (client, _events) = AcpClient::from_io(client_stdout_r, client_stdin_w);

        let server = tokio::spawn(async move {
            let mut lines = BufReader::new(agent_stdin_r).lines();
            let req_line = lines.next_line().await.unwrap().unwrap();
            let req: Value = serde_json::from_str(&req_line).unwrap();
            let id = req["id"].as_u64().unwrap();
            // Emit invalid UTF-8 noise first, then a valid JSON-RPC response.
            agent_stdout_w
                .write_all(b"\xff\xfe not utf8\n")
                .await
                .unwrap();
            let resp = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": 1,
                    "agentCapabilities": {}
                }
            });
            agent_stdout_w
                .write_all(format!("{resp}\n").as_bytes())
                .await
                .unwrap();
            agent_stdout_w.flush().await.unwrap();
        });

        let init = tokio::time::timeout(Duration::from_secs(2), client.initialize())
            .await
            .expect("initialize completes")
            .expect("initialize succeeds after invalid UTF-8 noise");
        assert_eq!(init.protocol_version, 1);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn null_id_agent_request_and_malformed_permission_get_rpc_errors() {
        let (mut agent_stdout_w, client_stdout_r) = tokio::io::duplex(4096);
        let (client_stdin_w, agent_stdin_r) = tokio::io::duplex(4096);
        let (_client, _events) = AcpClient::from_io(client_stdout_r, client_stdin_w);

        // 1. Unknown method with `"id": null` must receive a `-32601` error response.
        agent_stdout_w
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":null,\"method\":\"unknown/ping\"}\n")
            .await
            .unwrap();
        // 2. Malformed `session/request_permission` must receive `-32602`.
        agent_stdout_w
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":77,\"method\":\"session/request_permission\",\"params\":{\"bad\":true}}\n",
            )
            .await
            .unwrap();
        agent_stdout_w.flush().await.unwrap();

        let mut lines = BufReader::new(agent_stdin_r).lines();
        let line1 = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
            .await
            .expect("response to null-id request")
            .unwrap()
            .unwrap();
        let r1: Value = serde_json::from_str(&line1).unwrap();
        assert_eq!(r1["id"], Value::Null);
        assert_eq!(r1["error"]["code"], -32601);

        let line2 = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
            .await
            .expect("response to malformed permission")
            .unwrap()
            .unwrap();
        let r2: Value = serde_json::from_str(&line2).unwrap();
        assert_eq!(r2["id"], 77);
        assert_eq!(r2["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn response_without_result_or_error_and_duplicate_response() {
        let (mut agent_stdout_w, client_stdout_r) = tokio::io::duplex(4096);
        let (client_stdin_w, agent_stdin_r) = tokio::io::duplex(4096);
        let (client, _events) = AcpClient::from_io(client_stdout_r, client_stdin_w);

        let server = tokio::spawn(async move {
            let mut lines = BufReader::new(agent_stdin_r).lines();
            let req1: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let id1 = req1["id"].as_u64().unwrap();
            // Response with neither result nor error, plus a duplicate response for the same id.
            agent_stdout_w
                .write_all(format!("{{\"jsonrpc\":\"2.0\",\"id\":{id1}}}\n").as_bytes())
                .await
                .unwrap();
            agent_stdout_w
                .write_all(
                    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id1},\"result\":{{}}}}\n").as_bytes(),
                )
                .await
                .unwrap();
            agent_stdout_w.flush().await.unwrap();

            // Second request (`set_mode`) still works cleanly after duplicate response.
            let req2: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(req2["method"], "session/set_mode");
            assert_eq!(req2["params"]["sessionId"], "s1");
            assert_eq!(req2["params"]["modeId"], "bypass");
            let id2 = req2["id"].as_u64().unwrap();
            agent_stdout_w
                .write_all(
                    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id2},\"result\":{{}}}}\n").as_bytes(),
                )
                .await
                .unwrap();
            agent_stdout_w.flush().await.unwrap();
        });

        let err = client.initialize().await.unwrap_err();
        assert!(matches!(err, AcpError::Protocol { .. }), "got {err:?}");

        client.set_mode("s1", "bypass").await.unwrap();
        server.await.unwrap();
    }
}
