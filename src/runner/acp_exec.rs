//! Runner integration for Agent Client Protocol (ACP) harnesses.
//!
//! Bridges [`crate::runner::acp::AcpClient`] with Zori's process-group tracking,
//! `ObservedOutput` watchdog activity, live transcript/thought/tool-call streaming,
//! interactive `session/request_permission` → `OperatorQuestion` ASK handling,
//! `session/cancel` + `SIGTERM` cancellation, and ACP token/cost accounting.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::Notify;

use super::acp::{
    AcpClient, AcpError, AcpEvents, IncomingPermission, PermissionOption, PermissionOptionKind,
    PermissionOutcome, PromptResult, SessionEvent, SessionModes, SessionUpdate, StopReason,
    ToolCall, ToolCallStatus, ToolCallUpdate, Usage as AcpUsage, UsageUpdate, ACP_PROTOCOL_VERSION,
};
use super::capture::SharedBuf;
use super::exec::TrackedOutcome;
use super::groups::{self, GroupRegistration};
use super::questions::publish_questions;
use super::util::StopSet;
use super::{now_secs, render_argv, HEARTBEAT_SECS, LIVE_SECS};
use crate::artifacts;
use crate::config::PermissionMode;
use crate::connectors::CliUsage;
use crate::state::{
    Emitter, OperatorQuestion, Role, RunEvent, SessionRef, TaskStatus, ThoughtEntry, TokenUsage,
    ToolCallNode, Turn,
};
use crate::watchdog::activity::{Activity, ObservedOutput, EXTENSION};

/// Grace period after flushing `session/cancel` before escalating to `SIGTERM`.
const CANCEL_RPC_GRACE: Duration = Duration::from_millis(1500);
/// Remaining grace period to wait for `stopReason: "cancelled"` after `SIGTERM`.
const CANCEL_SIGTERM_GRACE: Duration = Duration::from_millis(3500);
/// Bound on flushing the `session/cancel` frame to child stdin.
const CANCEL_FLUSH_TIMEOUT: Duration = Duration::from_millis(500);
/// Grace period to wait for the child process to exit cleanly after closing stdin.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Result of running one ACP turn.
pub(super) struct AcpOutcome {
    pub tracked: TrackedOutcome,
    pub reply: String,
    pub session_id: Option<String>,
    pub usage: CliUsage,
    pub stream_error: Option<String>,
    /// True when `agent_message_chunk` already created a live `Role::Agent` turn in `node.turns`.
    pub streamed_turn: bool,
    /// Number of permission requests auto-rejected in unattended non-bypass mode.
    pub unattended_asks: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AbortKind {
    Stopped,
    TimedOut,
}

enum PermissionWaitOutcome {
    Answered,
    PromptFinished(std::result::Result<PromptResult, AcpError>),
    Aborted(AbortKind),
}

struct AcpStreamState {
    reply: String,
    stream_turn_idx: Option<usize>,
    in_thought: bool,
    bytes: usize,
    lines: usize,
    ask_buf: String,
    ask_fence: Option<char>,
    ask_enabled: bool,
    fallback_usage: Option<TokenUsage>,
    reported_cost: Option<f64>,
}

impl AcpStreamState {
    fn new(ask_enabled: bool) -> Self {
        Self {
            reply: String::new(),
            stream_turn_idx: None,
            in_thought: false,
            bytes: 0,
            lines: 0,
            ask_buf: String::new(),
            ask_fence: None,
            ask_enabled,
            fallback_usage: None,
            reported_cost: None,
        }
    }

    fn handle_event(&mut self, emitter: &Emitter, node_id: &str, event: SessionEvent) {
        match event.update {
            SessionUpdate::AgentMessageChunk { content, .. } => {
                self.in_thought = false;
                let Some(text) = content.text() else {
                    return;
                };
                if text.is_empty() {
                    return;
                }
                self.reply.push_str(text);
                self.bytes = self.bytes.saturating_add(text.len());
                self.lines = self.lines.saturating_add(text.matches('\n').count());
                let turn_idx = self.stream_turn_idx;
                let bytes = self.bytes;
                let lines = self.lines;
                let assigned = emitter.mutate(|st| {
                    let Some(n) = st.nodes.get_mut(node_id) else {
                        return turn_idx;
                    };
                    n.progress.bytes = bytes;
                    n.progress.lines = lines;
                    match turn_idx {
                        Some(idx) if idx < n.turns.len() => {
                            n.turns[idx].text.push_str(text);
                            Some(idx)
                        }
                        _ => {
                            let idx = n.turns.len();
                            n.turns.push(Turn {
                                role: Role::Agent,
                                text: text.to_owned(),
                                ts: now_secs(),
                            });
                            Some(idx)
                        }
                    }
                });
                self.stream_turn_idx = assigned;

                if self.ask_enabled {
                    self.ask_buf.push_str(text);
                    while let Some(pos) = self.ask_buf.find('\n') {
                        let complete: String = self.ask_buf.drain(..=pos).collect();
                        publish_questions(emitter, node_id, &complete, &mut self.ask_fence);
                    }
                }
            }
            SessionUpdate::AgentThoughtChunk { content, .. } => {
                let Some(text) = content.text() else {
                    return;
                };
                if text.is_empty() {
                    return;
                }
                self.bytes = self.bytes.saturating_add(text.len());
                let append = self.in_thought;
                let bytes = self.bytes;
                emitter.mutate(|st| {
                    let Some(n) = st.nodes.get_mut(node_id) else {
                        return;
                    };
                    n.progress.bytes = bytes;
                    if append {
                        if let Some(last) = n.thoughts.last_mut() {
                            last.text.push_str(text);
                            return;
                        }
                    }
                    n.thoughts.push(ThoughtEntry {
                        text: text.to_owned(),
                        ts: now_secs(),
                    });
                });
                self.in_thought = true;
            }
            SessionUpdate::ToolCall(tc) => {
                self.in_thought = false;
                apply_tool_call(emitter, node_id, tc);
            }
            SessionUpdate::ToolCallUpdate(tcu) => {
                self.in_thought = false;
                apply_tool_call_update(emitter, node_id, tcu);
            }
            SessionUpdate::UsageUpdate(u) => {
                self.record_usage_update(&u);
            }
            SessionUpdate::Plan(_)
            | SessionUpdate::UserMessageChunk { .. }
            | SessionUpdate::Other { .. } => {}
        }
    }

    fn flush_ask_tail(&mut self, emitter: &Emitter, node_id: &str) {
        if self.ask_enabled && !self.ask_buf.is_empty() {
            let rest = std::mem::take(&mut self.ask_buf);
            publish_questions(emitter, node_id, &rest, &mut self.ask_fence);
        }
    }

    fn record_usage_update(&mut self, u: &UsageUpdate) {
        if let Some(meta) = &u.meta {
            let input = meta
                .get("cognition.ai/inputTokens")
                .or_else(|| meta.get("inputTokens"))
                .and_then(serde_json::Value::as_u64);
            let output = meta
                .get("outputTokens")
                .or_else(|| meta.get("cognition.ai/outputTokens"))
                .and_then(serde_json::Value::as_u64);
            let cached = meta
                .get("cachedReadTokens")
                .or_else(|| meta.get("cognition.ai/cachedReadTokens"))
                .and_then(serde_json::Value::as_u64);
            if input.is_some() || output.is_some() {
                self.fallback_usage = Some(TokenUsage {
                    input: input.unwrap_or(0),
                    output: output.unwrap_or(0),
                    cached,
                    reasoning: None,
                });
            }
        }
        if let Some(cost_val) = &u.cost {
            let currency = cost_val
                .get("currency")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("USD");
            if currency.eq_ignore_ascii_case("USD") {
                if let Some(amount) = cost_val
                    .get("amount")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0)
                {
                    self.reported_cost = Some(amount);
                }
            }
        }
    }

    fn finalize_usage(&self, prompt_usage: Option<&AcpUsage>, model: Option<&str>) -> CliUsage {
        let tokens = prompt_usage
            .and_then(acp_usage_to_tokens)
            .or_else(|| self.fallback_usage.clone());
        let cost_usd = self
            .reported_cost
            .or_else(|| tokens.as_ref().and_then(|t| estimate_cost_usd(model, t)));
        CliUsage { tokens, cost_usd }
    }
}

fn acp_usage_to_tokens(u: &AcpUsage) -> Option<TokenUsage> {
    if u.input_tokens.is_none() && u.output_tokens.is_none() && u.total_tokens.is_none() {
        return None;
    }
    let input = u.input_tokens.unwrap_or_else(|| {
        u.total_tokens
            .unwrap_or(0)
            .saturating_sub(u.output_tokens.unwrap_or(0))
    });
    let output = u.output_tokens.unwrap_or(0);
    let cached = match (u.cached_read_tokens, u.cached_write_tokens) {
        (Some(r), Some(w)) => Some(r.saturating_add(w)),
        (Some(r), None) => Some(r),
        (None, Some(w)) => Some(w),
        (None, None) => None,
    };
    Some(TokenUsage {
        input,
        output,
        cached,
        reasoning: None,
    })
}

/// Estimate USD cost from token counts using known per-1M-token prices.
/// Returns `None` when the model has no known USD pricing (e.g. ACU-billed models).
pub(crate) fn estimate_cost_usd(model: Option<&str>, tokens: &TokenUsage) -> Option<f64> {
    let model = model?.trim().to_ascii_lowercase();
    if model.is_empty() {
        return None;
    }
    // Strip optional provider prefix (e.g. "anthropic/claude-sonnet-4-5").
    let name = model.rsplit('/').next().unwrap_or(&model);
    // (input $/1M, cached_read $/1M, output $/1M)
    let (in_per_m, cached_per_m, out_per_m) =
        if name.starts_with("claude-opus-4") || name.starts_with("claude-4-opus") {
            (15.0, 1.50, 75.0)
        } else if name.starts_with("claude-sonnet-4")
            || name.starts_with("claude-4-sonnet")
            || name.starts_with("claude-3-7-sonnet")
            || name.starts_with("claude-3-5-sonnet")
        {
            (3.0, 0.30, 15.0)
        } else if name.starts_with("claude-haiku-4")
            || name.starts_with("claude-3-5-haiku")
            || name.starts_with("claude-haiku-3-5")
        {
            (0.80, 0.08, 4.0)
        } else if name == "gpt-4o" || name.starts_with("gpt-4o-20") {
            (2.50, 1.25, 10.0)
        } else if name.starts_with("gpt-4o-mini") {
            (0.15, 0.075, 0.60)
        } else if name == "gpt-5"
            || name.starts_with("gpt-5-") && !name.contains("mini") && !name.contains("nano")
        {
            (1.25, 0.125, 10.0)
        } else if name.starts_with("gpt-5-mini") {
            (0.25, 0.025, 2.0)
        } else {
            return None;
        };
    let cached = tokens.cached.unwrap_or(0).min(tokens.input);
    let non_cached = tokens.input.saturating_sub(cached);
    let usd = (non_cached as f64 * in_per_m
        + cached as f64 * cached_per_m
        + tokens.output as f64 * out_per_m)
        / 1_000_000.0;
    Some(usd)
}

fn format_last_tool(
    title: Option<&str>,
    kind: Option<&str>,
    fallback_id: Option<&str>,
    status: Option<&ToolCallStatus>,
    exit_code: Option<i32>,
) -> String {
    let base = match (
        title.map(str::trim).filter(|s| !s.is_empty()),
        kind.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(t), Some(k)) => format!("{t} ({k})"),
        (Some(t), None) => t.to_owned(),
        (None, Some(k)) => k.to_owned(),
        (None, None) => fallback_id.unwrap_or("tool").to_owned(),
    };
    match (status, exit_code) {
        (Some(st), Some(code)) => format!("Last tool: {base} [{}, exit {code}]", st.as_str()),
        (Some(st), None) => format!("Last tool: {base} [{}]", st.as_str()),
        (None, Some(code)) => format!("Last tool: {base} [exit {code}]"),
        (None, None) => format!("Last tool: {base}"),
    }
}

fn apply_tool_call(emitter: &Emitter, node_id: &str, tc: ToolCall) {
    let mut output = String::new();
    for item in &tc.content {
        if let Some(t) = item.text() {
            output.push_str(t);
        }
    }
    let activity = format_last_tool(
        tc.title.as_deref(),
        tc.kind.as_deref(),
        Some(&tc.tool_call_id),
        tc.status.as_ref(),
        None,
    );
    emitter.mutate(|st| {
        let Some(n) = st.nodes.get_mut(node_id) else {
            return;
        };
        n.progress.activity = activity;
        if let Some(existing) = n.tool_calls.iter_mut().find(|c| c.id == tc.tool_call_id) {
            if tc.title.is_some() {
                existing.title = tc.title;
            }
            if tc.kind.is_some() {
                existing.kind = tc.kind;
            }
            if let Some(s) = tc.status {
                existing.status = Some(s.as_str().to_owned());
            }
            if !output.is_empty() {
                existing.output.push_str(&output);
            }
        } else {
            n.tool_calls.push(ToolCallNode {
                id: tc.tool_call_id,
                title: tc.title,
                kind: tc.kind,
                status: tc.status.map(|s| s.as_str().to_owned()),
                exit_code: None,
                output,
                ts: now_secs(),
            });
        }
    });
}

fn apply_tool_call_update(emitter: &Emitter, node_id: &str, tcu: ToolCallUpdate) {
    let text_out = tcu.text_output();
    let exit_code = tcu.terminal_exit.as_ref().and_then(|e| e.exit_code);
    emitter.mutate(|st| {
        let Some(n) = st.nodes.get_mut(node_id) else {
            return;
        };
        let node = match n.tool_calls.iter_mut().find(|c| c.id == tcu.tool_call_id) {
            Some(existing) => existing,
            None => {
                n.tool_calls.push(ToolCallNode {
                    id: tcu.tool_call_id.clone(),
                    title: None,
                    kind: None,
                    status: None,
                    exit_code: None,
                    output: String::new(),
                    ts: now_secs(),
                });
                n.tool_calls.last_mut().unwrap()
            }
        };
        if tcu.title.is_some() {
            node.title = tcu.title;
        }
        if tcu.kind.is_some() {
            node.kind = tcu.kind;
        }
        if let Some(s) = &tcu.status {
            node.status = Some(s.as_str().to_owned());
        }
        if exit_code.is_some() {
            node.exit_code = exit_code;
        }
        if !text_out.is_empty() {
            node.output.push_str(&text_out);
        }
        n.progress.activity = format_last_tool(
            node.title.as_deref(),
            node.kind.as_deref(),
            Some(&node.id),
            tcu.status.as_ref(),
            node.exit_code,
        );
    });
}

fn format_permission_question(tc: &ToolCall) -> String {
    let title = tc
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Tool call");
    let detail = tc
        .meta
        .as_ref()
        .and_then(|m| {
            m.get("cognition.ai/editableCommand")
                .or_else(|| m.get("permissionRule"))
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| {
            tc.raw_input
                .as_ref()
                .and_then(|v| v.get("command").and_then(serde_json::Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match detail {
        Some(cmd) => format!("Permission required for {title}: {cmd}"),
        None => format!("Permission required for {title}"),
    }
}

fn permission_option_label(opt: &PermissionOption) -> String {
    let name = opt.name.trim();
    if name.is_empty() {
        opt.option_id.clone()
    } else {
        name.to_owned()
    }
}

pub(crate) fn resolve_permission_answer(
    answer: &str,
    options: &[PermissionOption],
) -> PermissionOutcome {
    let trimmed = answer.trim();
    if trimmed.eq_ignore_ascii_case("cancel") || trimmed.eq_ignore_ascii_case("cancelled") {
        return PermissionOutcome::Cancelled;
    }
    // 1. Exact match on option_id or display name (case-insensitive).
    if let Some(opt) = options.iter().find(|o| {
        o.option_id.eq_ignore_ascii_case(trimmed) || o.name.trim().eq_ignore_ascii_case(trimmed)
    }) {
        return PermissionOutcome::Selected {
            option_id: opt.option_id.clone(),
        };
    }
    // 2. Semantic shorthand from terminal/free-text operator replies.
    let lower = trimmed.to_ascii_lowercase();
    let pick_kind = |kind: PermissionOptionKind| {
        options
            .iter()
            .find(|o| o.kind == kind)
            .map(|o| PermissionOutcome::Selected {
                option_id: o.option_id.clone(),
            })
    };
    match lower.as_str() {
        "allow" | "yes" | "y" | "ok" | "approve" => pick_kind(PermissionOptionKind::AllowOnce)
            .or_else(|| pick_kind(PermissionOptionKind::AllowAlways))
            .unwrap_or(PermissionOutcome::Cancelled),
        "always" | "allow_always" => pick_kind(PermissionOptionKind::AllowAlways)
            .or_else(|| pick_kind(PermissionOptionKind::AllowOnce))
            .unwrap_or(PermissionOutcome::Cancelled),
        "reject" | "deny" | "no" | "n" => pick_kind(PermissionOptionKind::RejectOnce)
            .or_else(|| pick_kind(PermissionOptionKind::RejectAlways))
            .unwrap_or(PermissionOutcome::Cancelled),
        "reject_always" | "deny_always" => pick_kind(PermissionOptionKind::RejectAlways)
            .or_else(|| pick_kind(PermissionOptionKind::RejectOnce))
            .unwrap_or(PermissionOutcome::Cancelled),
        _ => PermissionOutcome::Cancelled,
    }
}

fn default_unattended_permission(
    options: &[PermissionOption],
    effective_mode: PermissionMode,
) -> (PermissionOutcome, bool) {
    if effective_mode == PermissionMode::Bypass {
        let outcome = options
            .iter()
            .find(|o| matches!(o.kind, PermissionOptionKind::AllowOnce))
            .or_else(|| {
                options
                    .iter()
                    .find(|o| matches!(o.kind, PermissionOptionKind::AllowAlways))
            })
            .map(|o| PermissionOutcome::Selected {
                option_id: o.option_id.clone(),
            })
            .unwrap_or(PermissionOutcome::Cancelled);
        let approved = matches!(outcome, PermissionOutcome::Selected { .. });
        return (outcome, approved);
    }
    let outcome = options
        .iter()
        .find(|o| matches!(o.kind, PermissionOptionKind::RejectOnce))
        .or_else(|| {
            options
                .iter()
                .find(|o| matches!(o.kind, PermissionOptionKind::RejectAlways))
        })
        .map(|o| PermissionOutcome::Selected {
            option_id: o.option_id.clone(),
        })
        .unwrap_or(PermissionOutcome::Cancelled);
    (outcome, false)
}

/// Map a semantic Zori [`PermissionMode`] onto an ACP mode id advertised in
/// `session/new` or `session/load` (`modes.available_modes`). Returns `None`
/// when the target mode is already active or not offered by the agent.
fn select_acp_mode_id(mode: PermissionMode, modes: &SessionModes) -> Option<&str> {
    let find = |id: &str| {
        modes
            .available_modes
            .iter()
            .find(|m| m.id == id)
            .map(|m| m.id.as_str())
    };
    let target = match mode {
        PermissionMode::Bypass => find("bypass"),
        PermissionMode::AcceptEdits => find("accept-edits"),
        PermissionMode::Plan => find("plan"),
        PermissionMode::Default => find("default").or_else(|| {
            if modes.current_mode_id.as_deref() == Some("bypass") {
                find("accept-edits").or_else(|| find("ask"))
            } else {
                None
            }
        }),
    }?;
    if modes.current_mode_id.as_deref() == Some(target) {
        return None;
    }
    Some(target)
}

#[allow(clippy::too_many_arguments)]
async fn handle_permission_request<F>(
    incoming: IncomingPermission,
    emitter: &Emitter,
    node_id: &str,
    ask_enabled: bool,
    effective_mode: PermissionMode,
    ask_timeout_secs: u64,
    answers: &Arc<Notify>,
    stop: &StopSet,
    deadline: &mut tokio::time::Instant,
    activity: &mut Option<Activity>,
    mut prompt_fut: Pin<&mut F>,
    unattended_asks: &mut u32,
) -> PermissionWaitOutcome
where
    F: Future<Output = std::result::Result<PromptResult, AcpError>>,
{
    let question_text = format_permission_question(&incoming.request.tool_call);

    if !ask_enabled {
        let (outcome, approved) =
            default_unattended_permission(&incoming.request.options, effective_mode);
        let note = if approved {
            format!("[acp] unattended bypass: auto-approved permission request ({question_text})")
        } else {
            *unattended_asks = unattended_asks.saturating_add(1);
            format!("[acp] unattended permission request rejected ({question_text})")
        };
        emitter.emit(RunEvent::Notice(node_id, &note));
        let _ = incoming.respond(outcome);
        return PermissionWaitOutcome::Answered;
    }

    // Drain any recent stdout evidence (including the bytes of this permission
    // request itself) before entering the operator wait, so the request frame
    // cannot later trigger a spurious watchdog deadline extension.
    if let Some(a) = activity.as_mut() {
        let _ = a.take_recent(Instant::now(), std::time::SystemTime::now());
    }

    let option_labels: Vec<String> = incoming
        .request
        .options
        .iter()
        .map(permission_option_label)
        .collect();

    let qid = emitter.mutate(|st| {
        let n = st.nodes.get_mut(node_id)?;
        let id = n.questions.len() + 1;
        n.questions.push(OperatorQuestion {
            id,
            text: question_text.clone(),
            options: option_labels.clone(),
            inline: false,
            answer: None,
            closed: false,
        });
        n.ask = Some(format!("ASK: {question_text}"));
        n.status = TaskStatus::Waiting;
        Some(id)
    });
    let Some(qid) = qid else {
        let _ = incoming.cancel();
        return PermissionWaitOutcome::Answered;
    };

    // Freeze the attempt execution deadline while waiting on the operator, and
    // apply `ask_timeout_secs` (0 = wait indefinitely), matching textual ASK.
    let wait_start = tokio::time::Instant::now();
    let ask_deadline =
        (ask_timeout_secs > 0).then(|| wait_start + Duration::from_secs(ask_timeout_secs));

    let answer_text = loop {
        // Register waiter BEFORE inspecting state so no notification can be missed.
        let notified = answers.notified();
        tokio::pin!(notified);

        let existing = emitter.snapshot().nodes.get(node_id).and_then(|n| {
            n.questions
                .iter()
                .find(|q| q.id == qid)
                .and_then(|q| q.answer.clone())
        });
        if let Some(ans) = existing {
            break ans;
        }

        let ask_sleep = async {
            match ask_deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            biased;
            res = prompt_fut.as_mut() => {
                close_permission_question(emitter, node_id, qid, false);
                let _ = incoming.cancel();
                return PermissionWaitOutcome::PromptFinished(res);
            }
            _ = stop.fired() => {
                close_permission_question(emitter, node_id, qid, false);
                let _ = incoming.cancel();
                return PermissionWaitOutcome::Aborted(AbortKind::Stopped);
            }
            _ = &mut notified => {}
            _ = ask_sleep => {
                close_permission_question(emitter, node_id, qid, false);
                let _ = incoming.cancel();
                return PermissionWaitOutcome::Aborted(AbortKind::TimedOut);
            }
        }
    };

    *deadline += wait_start.elapsed();
    close_permission_question(emitter, node_id, qid, true);
    let outcome = resolve_permission_answer(&answer_text, &incoming.request.options);
    let _ = incoming.respond(outcome);
    PermissionWaitOutcome::Answered
}

fn close_permission_question(emitter: &Emitter, node_id: &str, qid: usize, resume_running: bool) {
    emitter.mutate(|st| {
        if let Some(n) = st.nodes.get_mut(node_id) {
            if let Some(q) = n.questions.iter_mut().find(|q| q.id == qid) {
                q.closed = true;
            }
            n.ask = None;
            if resume_running && n.status == TaskStatus::Waiting {
                n.status = TaskStatus::Running;
            }
        }
    });
}

async fn read_stderr(stream: tokio::process::ChildStderr, buf: SharedBuf) {
    let mut reader = BufReader::new(stream).lines();
    while let Ok(Some(line)) = reader.next_line().await {
        buf.push_line(&line);
    }
}

/// Spawn an ACP harness, perform the JSON-RPC lifecycle (`initialize` →
/// `session/new` or `session/load` → `session/prompt`), stream updates and
/// handle permission prompts, and tear down cleanly on completion, stop, or timeout.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_acp(
    program: &str,
    argv: &[String],
    prompt: &str,
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
    node_id: &str,
    emitter: &Emitter,
    mut activity: Option<Activity>,
    resume_session_id: Option<&str>,
    model: Option<&str>,
    permission_mode: Option<PermissionMode>,
    ask_enabled: bool,
    ask_timeout_secs: u64,
    answers: &Arc<Notify>,
    stop: &StopSet,
) -> Result<AcpOutcome> {
    let effective_mode = permission_mode.unwrap_or(PermissionMode::Bypass);
    let mut cmd = Command::new(program);
    cmd.args(&argv[1..]); // argv[0] is the program
    cmd.current_dir(cwd);
    for (k, v) in env {
        cmd.env(k, v);
    }
    crate::auth::scrub_tokio_command(&mut cmd);
    cmd.stdin(Stdio::piped());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    cmd.kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);

    let Some(mut child) = stop
        .spawn(&mut cmd)
        .with_context(|| format!("spawning '{program}': {}", render_argv(argv)))?
    else {
        return Ok(AcpOutcome {
            tracked: TrackedOutcome {
                started_at: None,
                process: None,
                stdout: String::new(),
                stderr: String::new(),
                exit_code: None,
                timed_out: false,
                timeout,
                success: false,
                stopped: true,
                shutdown: stop.is_shutdown(),
                exited_group: None,
            },
            reply: String::new(),
            session_id: resume_session_id.map(str::to_owned),
            usage: CliUsage::default(),
            stream_error: None,
            streamed_turn: false,
            unattended_asks: 0,
        });
    };

    let group = GroupRegistration::register(child.id());
    let started_at = now_secs();
    emitter.start_execution(node_id, started_at);

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| anyhow!("no stdin handle"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("no stdout handle"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("no stderr handle"))?;

    // Wrap child stdout in ObservedOutput so every incoming JSON-RPC byte ticks
    // Activity::take_recent() automatically (Report П7).
    let observed_stdout = ObservedOutput(stdout, activity.as_ref().map(|a| a.stdout.clone()));
    let (client, mut events): (AcpClient, AcpEvents) = AcpClient::from_io(observed_stdout, stdin);

    let err_buf = SharedBuf::default();
    let mut stderr_task = tokio::spawn(read_stderr(stderr, err_buf.clone()));

    let start = Instant::now();
    let timer_start = tokio::time::Instant::now();
    let mut deadline = timer_start + timeout;
    let mut timed_out = false;
    let mut stopped = false;
    let mut shutdown = false;

    let mut ticker = tokio::time::interval(Duration::from_secs(HEARTBEAT_SECS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;

    let mut live = tokio::time::interval(Duration::from_secs(LIVE_SECS));
    live.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    live.tick().await;

    let mut stream_state = AcpStreamState::new(ask_enabled);
    let mut session_id: Option<String> = resume_session_id.map(str::to_owned);
    let mut session_modes: Option<SessionModes> = None;
    let mut prompt_result: Option<std::result::Result<PromptResult, AcpError>> = None;
    let mut handshake_error: Option<AcpError> = None;
    let mut unattended_asks: u32 = 0;

    // 1. Handshake: initialize → session/new or session/load (with fallback) → session/set_mode.
    let init_res = tokio::select! {
        biased;
        r = client.initialize() => Some(r),
        _ = stop.fired() => {
            stopped = true;
            shutdown = stop.is_shutdown();
            None
        }
        _ = tokio::time::sleep_until(deadline) => {
            timed_out = true;
            None
        }
    };

    if let Some(Ok(init)) = init_res {
        if init.protocol_version != ACP_PROTOCOL_VERSION {
            let note = format!(
                "[acp] protocolVersion mismatch: expected {ACP_PROTOCOL_VERSION}, agent reported {}",
                init.protocol_version
            );
            emitter.emit(RunEvent::Notice(node_id, &note));
        }

        let mut need_new_session = resume_session_id.is_none();
        if let Some(existing_id) = resume_session_id {
            if !init.agent_capabilities.load_session {
                let note = format!(
                    "[acp] agent does not advertise loadSession; starting a fresh session instead of resuming '{existing_id}'"
                );
                emitter.emit(RunEvent::Notice(node_id, &note));
                need_new_session = true;
            } else {
                let load_res = tokio::select! {
                    biased;
                    r = client.load_session(existing_id, cwd) => Some(r),
                    _ = stop.fired() => {
                        stopped = true;
                        shutdown = stop.is_shutdown();
                        None
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        timed_out = true;
                        None
                    }
                };
                match load_res {
                    Some(Ok(ls)) => {
                        session_modes = ls.modes;
                        // Discard history replay notifications emitted during `session/load`
                        // so they do not duplicate prior turns into this turn's reply.
                        while events.updates.try_recv().is_ok() {}
                    }
                    Some(Err(AcpError::Rpc { message, code, .. })) => {
                        // Session is missing/expired/unloadable on the agent side:
                        // fall back to a fresh session so steer/nudge/answer can recover
                        // instead of leaving `node.session` permanently stuck.
                        let note = format!(
                            "[acp] session/load failed for '{existing_id}' ({code}: {message}); falling back to a fresh session"
                        );
                        emitter.emit(RunEvent::Notice(node_id, &note));
                        need_new_session = true;
                    }
                    Some(Err(e)) => handshake_error = Some(e),
                    None => {}
                }
            }
        }

        if need_new_session && !stopped && !timed_out && handshake_error.is_none() {
            let new_res = tokio::select! {
                biased;
                r = client.new_session(cwd) => Some(r),
                _ = stop.fired() => {
                    stopped = true;
                    shutdown = stop.is_shutdown();
                    None
                }
                _ = tokio::time::sleep_until(deadline) => {
                    timed_out = true;
                    None
                }
            };
            match new_res {
                Some(Ok(ns)) => {
                    session_id = Some(ns.session_id.clone());
                    session_modes = ns.modes;
                    let sess = SessionRef::Devin { id: ns.session_id };
                    emitter.mutate(|st| {
                        if let Some(n) = st.nodes.get_mut(node_id) {
                            n.session = Some(sess);
                        }
                    });
                }
                Some(Err(e)) => handshake_error = Some(e),
                None => {}
            }
        }

        if !stopped && !timed_out && handshake_error.is_none() {
            if let (Some(sid), Some(target_mode)) = (
                session_id.as_deref(),
                session_modes
                    .as_ref()
                    .and_then(|m| select_acp_mode_id(effective_mode, m)),
            ) {
                let mode_res = tokio::select! {
                    biased;
                    r = client.set_mode(sid, target_mode) => Some(r),
                    _ = stop.fired() => {
                        stopped = true;
                        shutdown = stop.is_shutdown();
                        None
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        timed_out = true;
                        None
                    }
                };
                match mode_res {
                    Some(Ok(())) => {}
                    Some(Err(e @ (AcpError::Rpc { .. } | AcpError::Protocol { .. }))) => {
                        let note = format!(
                            "[acp] session/set_mode('{target_mode}') was not accepted ({e}); continuing with agent default mode"
                        );
                        emitter.emit(RunEvent::Notice(node_id, &note));
                    }
                    Some(Err(e)) => handshake_error = Some(e),
                    None => {}
                }
            }
        }
    } else if let Some(Err(e)) = init_res {
        handshake_error = Some(e);
    }

    // 2. Prompt turn with concurrent update streaming, permission handling,
    //    heartbeat/progress updates, watchdog deadline extension, and cancel.
    if !stopped && !timed_out && handshake_error.is_none() {
        if let Some(sid) = session_id.clone() {
            let cancel_handle = client.cancel_handle();
            let prompt_fut = client.prompt(&sid, prompt);
            tokio::pin!(prompt_fut);

            loop {
                tokio::select! {
                    biased;
                    res = &mut prompt_fut => {
                        prompt_result = Some(res);
                        break;
                    }
                    Some(ev) = events.updates.recv() => {
                        stream_state.handle_event(emitter, node_id, ev);
                    }
                    Some(perm) = events.permissions.recv() => {
                        match handle_permission_request(
                            perm,
                            emitter,
                            node_id,
                            ask_enabled,
                            effective_mode,
                            ask_timeout_secs,
                            answers,
                            stop,
                            &mut deadline,
                            &mut activity,
                            prompt_fut.as_mut(),
                            &mut unattended_asks,
                        ).await {
                            PermissionWaitOutcome::Answered => {}
                            PermissionWaitOutcome::PromptFinished(res) => {
                                prompt_result = Some(res);
                                break;
                            }
                            PermissionWaitOutcome::Aborted(AbortKind::Stopped) => {
                                stopped = true;
                                shutdown = stop.is_shutdown();
                                break;
                            }
                            PermissionWaitOutcome::Aborted(AbortKind::TimedOut) => {
                                timed_out = true;
                                break;
                            }
                        }
                    }
                    _ = stop.fired() => {
                        shutdown = stop.is_shutdown();
                        let reason = if shutdown {
                            "zori shutdown — cancelling ACP session"
                        } else {
                            "stopped by operator — cancelling ACP session"
                        };
                        emitter.emit(RunEvent::Notice(node_id, reason));
                        stopped = true;
                        break;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        let evidence = activity
                            .as_mut()
                            .and_then(|a| a.take_recent(Instant::now(), std::time::SystemTime::now()));
                        if let Some(reason) = evidence {
                            deadline = tokio::time::Instant::now() + EXTENSION;
                            let note = format!("[watchdog] {reason}. Deadline extended by 10 minutes.");
                            emitter.emit(RunEvent::Notice(node_id, &note));
                            emitter.append_turn(node_id, Role::System, note);
                            emitter.mutate(|st| {
                                if let Some(n) = st.nodes.get_mut(node_id) {
                                    n.nudges.push(now_secs());
                                }
                            });
                        } else {
                            timed_out = true;
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        let secs = start.elapsed().as_secs();
                        emitter.emit(RunEvent::Progress(node_id, secs, stream_state.bytes));
                        emitter.mutate(|st| {
                            if let Some(n) = st.nodes.get_mut(node_id) {
                                n.progress.elapsed_secs = secs;
                            }
                        });
                    }
                    _ = live.tick() => {
                        let secs = start.elapsed().as_secs();
                        emitter.mutate(|st| {
                            if let Some(n) = st.nodes.get_mut(node_id) {
                                n.progress.elapsed_secs = secs;
                            }
                        });
                    }
                }
            }

            // On operator stop or watchdog timeout: flush `session/cancel` first
            // and give the agent a clean RPC window to return `cancelled`, then
            // escalate to `SIGTERM` for the remainder of the grace period (П6).
            if (stopped || timed_out) && prompt_result.is_none() {
                let _ = tokio::time::timeout(
                    CANCEL_FLUSH_TIMEOUT,
                    cancel_handle.cancel_and_flush(&sid),
                )
                .await;
                let rpc_grace = tokio::time::sleep(CANCEL_RPC_GRACE);
                tokio::pin!(rpc_grace);
                loop {
                    tokio::select! {
                        biased;
                        res = &mut prompt_fut => {
                            prompt_result = Some(res);
                            break;
                        }
                        Some(ev) = events.updates.recv() => {
                            stream_state.handle_event(emitter, node_id, ev);
                        }
                        _ = &mut rpc_grace => {
                            break;
                        }
                    }
                }
                if prompt_result.is_none() {
                    group.send_sigterm();
                    let sigterm_grace = tokio::time::sleep(CANCEL_SIGTERM_GRACE);
                    tokio::pin!(sigterm_grace);
                    loop {
                        tokio::select! {
                            biased;
                            res = &mut prompt_fut => {
                                prompt_result = Some(res);
                                break;
                            }
                            Some(ev) = events.updates.recv() => {
                                stream_state.handle_event(emitter, node_id, ev);
                            }
                            _ = &mut sigterm_grace => {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    // Drain any buffered updates that arrived right before prompt returned.
    while let Ok(ev) = events.updates.try_recv() {
        stream_state.handle_event(emitter, node_id, ev);
    }
    stream_state.flush_ask_tail(emitter, node_id);

    // Close stdin so the ACP server exits cleanly.
    client.close();
    drop(client);

    let timeout = deadline.duration_since(timer_start);
    if timed_out {
        emitter.emit(RunEvent::Notice(
            node_id,
            &format!("TIMED OUT after {}s — killing group", timeout.as_secs()),
        ));
    }

    // Wait for child exit; escalate to group SIGTERM→SIGKILL if it does not exit.
    let mut exit_res = tokio::time::timeout(EXIT_GRACE, groups::wait_for_exit(&mut child))
        .await
        .ok();
    if exit_res.is_none() || timed_out || stopped || matches!(exit_res, Some(Err(_))) {
        if exit_res.is_none() {
            group.kill_group().await;
            let _ = child.start_kill();
            exit_res =
                tokio::time::timeout(Duration::from_secs(2), groups::wait_for_exit(&mut child))
                    .await
                    .ok();
        } else if timed_out || stopped {
            group.kill_remaining();
        }
    }
    #[cfg(unix)]
    if matches!(exit_res, Some(Ok(false))) {
        group.kill_remaining();
    }

    let execution_ended_at = now_secs();
    emitter.end_execution(node_id, execution_ended_at);

    let _ = tokio::time::timeout(Duration::from_secs(3), &mut stderr_task).await;
    stderr_task.abort();

    emitter.mutate(|st| {
        if let Some(n) = st.nodes.get_mut(node_id) {
            n.progress.elapsed_secs = start.elapsed().as_secs();
            n.progress.bytes = stream_state.bytes;
            n.progress.lines = stream_state.lines;
        }
    });

    let stderr_text = err_buf.snapshot();

    let (exit_code, process, exited_group) = if matches!(exit_res, Some(Ok(true))) {
        (
            Some(0),
            Some(artifacts::ProcessExit {
                exited_at: execution_ended_at,
                code: Some(0),
                signal: None,
            }),
            Some((group, child)),
        )
    } else {
        drop(group);
        let reaped = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        let status = reaped.ok().and_then(|r| r.ok());
        let process = status.map(|status| {
            #[cfg(unix)]
            use std::os::unix::process::ExitStatusExt;
            artifacts::ProcessExit {
                exited_at: execution_ended_at,
                code: status.code(),
                #[cfg(unix)]
                signal: status.signal(),
                #[cfg(not(unix))]
                signal: None,
            }
        });
        let code = if timed_out || stopped {
            None
        } else {
            status.and_then(|s| s.code())
        };
        (code, process, None)
    };

    // Classify ACP protocol result into success / stream_error / usage.
    let (acp_ok, stream_error, prompt_usage) = if stopped || timed_out {
        let u = match &prompt_result {
            Some(Ok(pr)) => pr.usage.clone(),
            _ => None,
        };
        (false, None, u)
    } else if let Some(err) = handshake_error {
        (false, Some(err.to_string()), None)
    } else {
        match prompt_result {
            Some(Ok(pr)) => match pr.stop_reason {
                StopReason::EndTurn => (true, None, pr.usage),
                StopReason::Cancelled => (false, Some("ACP turn cancelled".to_owned()), pr.usage),
                other => (
                    false,
                    Some(format!("ACP turn stopped with reason: {}", other.as_str())),
                    pr.usage,
                ),
            },
            Some(Err(err)) => (false, Some(err.to_string()), None),
            None => (
                false,
                Some("ACP agent closed stdout (EOF) without stopReason".to_owned()),
                None,
            ),
        }
    };

    let usage = stream_state.finalize_usage(prompt_usage.as_ref(), model);
    let success = acp_ok && !timed_out && !stopped;

    let tracked = TrackedOutcome {
        started_at: Some(started_at),
        process,
        stdout: stream_state.reply.clone(),
        stderr: stderr_text,
        exit_code,
        timed_out,
        timeout,
        success,
        stopped,
        shutdown,
        exited_group,
    };

    Ok(AcpOutcome {
        tracked,
        reply: stream_state.reply,
        session_id,
        usage,
        stream_error,
        streamed_turn: stream_state.stream_turn_idx.is_some(),
        unattended_asks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_cost_usd_computes_known_models_and_returns_none_for_unknown() {
        let usage = TokenUsage {
            input: 100_000,
            output: 10_000,
            cached: Some(50_000),
            reasoning: None,
        };
        let sonnet = estimate_cost_usd(Some("claude-sonnet-4-5"), &usage).unwrap();
        // 50k * 3.0 + 50k * 0.30 + 10k * 15.0 = 150k + 15k + 150k = 315k / 1M = 0.315
        assert!((sonnet - 0.315).abs() < 1e-9, "got {sonnet}");

        let prefixed = estimate_cost_usd(Some("anthropic/claude-sonnet-4-5"), &usage).unwrap();
        assert!((prefixed - 0.315).abs() < 1e-9);

        assert!(estimate_cost_usd(Some("swe-2-1-medium"), &usage).is_none());
        assert!(estimate_cost_usd(None, &usage).is_none());
    }

    #[test]
    fn resolve_permission_answer_matches_id_name_and_shorthand() {
        let opts = vec![
            PermissionOption {
                option_id: "allow_once".into(),
                name: "Allow once".into(),
                kind: PermissionOptionKind::AllowOnce,
            },
            PermissionOption {
                option_id: "switch_bypass".into(),
                name: "Switch to bypass".into(),
                kind: PermissionOptionKind::AllowAlways,
            },
            PermissionOption {
                option_id: "reject_once".into(),
                name: "Reject".into(),
                kind: PermissionOptionKind::RejectOnce,
            },
        ];

        assert_eq!(
            resolve_permission_answer("Allow once", &opts),
            PermissionOutcome::Selected {
                option_id: "allow_once".into()
            }
        );
        assert_eq!(
            resolve_permission_answer("reject_once", &opts),
            PermissionOutcome::Selected {
                option_id: "reject_once".into()
            }
        );
        assert_eq!(
            resolve_permission_answer("yes", &opts),
            PermissionOutcome::Selected {
                option_id: "allow_once".into()
            }
        );
        assert_eq!(
            resolve_permission_answer("no", &opts),
            PermissionOutcome::Selected {
                option_id: "reject_once".into()
            }
        );
        assert_eq!(
            resolve_permission_answer("cancel", &opts),
            PermissionOutcome::Cancelled
        );
        assert_eq!(
            resolve_permission_answer("something unknown", &opts),
            PermissionOutcome::Cancelled
        );
    }
}
