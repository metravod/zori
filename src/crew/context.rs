//! Prompt assembly, skill auto-attachment, and context budgeting for Crew (§4.5, §5, §7).

use std::fmt::Write as _;

use anyhow::Result;

use crate::config::{Flow, FlowMode, PermissionMode, ResolvedCrewConfig, Task};
use crate::connectors::Connector;
use crate::crew::model::{
    AskWait, AskWaitStatus, CrewArtifact, CrewInvocation, CrewMessage, CrewRosterEntry, CrewState,
    InvocationStatus, InvocationTrigger,
};
use crate::skills;
use crate::state::RunState;
use crate::team;
use crate::watchdog::Settings;

/// Chat summary truncation threshold (approved operator decision #5):
/// `output.md` is always written to disk, and its artifact chip is attached to
/// the Team Chat message when stdout exceeds this threshold.
pub const CHAT_SUMMARY_MAX_CHARS: usize = 1500;

const CHAIN_CONTEXT_MAX_MESSAGES: usize = 6;
const CHAIN_CONTEXT_MSG_MAX_CHARS: usize = 600;
const CHAIN_CONTEXT_MAX_BYTES: usize = 4096;
const OWN_HISTORY_MAX_BYTES: usize = 6144;
const OWN_HISTORY_SUMMARY_MAX_CHARS: usize = 400;
const ARTIFACT_BLOCK_MAX_BYTES: usize = 2048;

/// Auto-attach the built-in `zori-crew` skill to a Crew task unless disabled
/// via `flow.crew.skill: false` (§5.1). Kept as a dedicated Crew hook (never
/// inside `skills::effective` or `team_context`).
pub fn attach_crew_skill(flow: &Flow, task: &mut Task) {
    if flow.mode != FlowMode::Crew {
        return;
    }
    let enabled = flow.crew.as_ref().and_then(|c| c.skill).unwrap_or(true);
    if !enabled {
        return;
    }
    if !task.skills.iter().any(|s| s == "zori-crew")
        && !flow.skills.iter().any(|s| s == "zori-crew")
    {
        task.skills.push("zori-crew".to_string());
    }
}

/// Determine whether a Crew member runs in read-only mode (§6.2, Decision #3).
/// Explicit `task.read_only` always wins; fallback to `permission_mode == Plan`
/// applies only to harnesses that actually declare `permission_modes`.
pub fn is_member_read_only(flow: &Flow, task: &Task, conn: &Connector) -> bool {
    if task.read_only {
        return true;
    }
    if conn.permission_modes.is_empty() {
        return false;
    }
    crate::runner::effective_permission_mode(flow, task) == Some(PermissionMode::Plan)
}

/// Whether `conn` supports native session resume in Crew (§5.3).
/// `transcript_chat` harnesses use Crew's bounded rolling context instead of
/// unbounded transcript replay.
pub fn is_connector_resumable(conn: &Connector) -> bool {
    !conn.transcript_chat && crate::connectors::steerable(conn)
}

/// Truncate stdout for Team Chat display (Decision #5).
/// Returns `(summary, truncated)`. When `truncated == true`, callers attach
/// `output.md` to `msg.artifacts`.
pub fn truncate_chat_summary(stdout: &str, max_chars: usize) -> (String, bool) {
    let trimmed = stdout.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return (trimmed.to_string(), false);
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    // Prefer cutting on a paragraph or line boundary when reasonably close to max_chars.
    let cut = prefix
        .rfind("\n\n")
        .filter(|&i| i >= prefix.len() / 2)
        .or_else(|| prefix.rfind('\n').filter(|&i| i >= prefix.len() * 2 / 3))
        .or_else(|| prefix.rfind(' ').filter(|&i| i >= prefix.len() * 3 / 4))
        .unwrap_or(prefix.len());
    let body = prefix[..cut].trim_end();
    (format!("{body}\n\n… (полный вывод в output.md)"), true)
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_author(author: &str) -> String {
    if matches!(author, "user" | "system") {
        author.to_string()
    } else {
        format!("@{author}")
    }
}

fn render_artifact_lines(
    crew: &CrewState,
    artifact_ids: &[String],
    heading: &str,
) -> Option<String> {
    if artifact_ids.is_empty() {
        return None;
    }
    let mut out = String::new();
    let _ = writeln!(out, "{heading}");
    let mut used = out.len();
    let mut count = 0usize;
    for id in artifact_ids {
        let Some(art) = crew.artifacts.get(id) else {
            continue;
        };
        let desc = art
            .description
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!(" — {}", clip_chars(d, 120)))
            .unwrap_or_default();
        let line = format!(
            "- `{}` (`{}`, {}, from {}){} — read via `zori crew artifact {}`\n",
            art.id,
            art.name,
            format_bytes(art.bytes),
            format_author(&art.member),
            desc,
            art.id
        );
        if used + line.len() > ARTIFACT_BLOCK_MAX_BYTES && count > 0 {
            out.push_str("- … (use `zori crew artifacts` to list all artifacts)\n");
            break;
        }
        used += line.len();
        count += 1;
        out.push_str(&line);
    }
    (count > 0).then_some(out)
}

fn render_ask_resume_body(crew: &CrewState, inv: &CrewInvocation) -> String {
    let mut out = String::new();
    let waits: Vec<&AskWait> = inv
        .ask_resume_waits
        .iter()
        .filter_map(|id| crew.ask_waits.get(id))
        .collect();
    for w in waits {
        let msg_part = w
            .reply_message_id
            .as_deref()
            .map(|id| format!("msg: {id}, "))
            .unwrap_or_default();
        let status = match w.status {
            AskWaitStatus::Answered => "done",
            AskWaitStatus::Failed => "failed",
            AskWaitStatus::Stopped => "stopped",
            AskWaitStatus::Cancelled => "cancelled",
            AskWaitStatus::Waiting => "waiting",
        };
        let _ = writeln!(
            out,
            "## Reply from @{} ({msg_part}status: {status})",
            w.target_member
        );
        let summary = w
            .reply_summary
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("(no summary returned)");
        out.push_str(summary.trim());
        out.push('\n');
        if !w.reply_artifacts.is_empty() {
            out.push_str("Artifacts:\n");
            for aid in &w.reply_artifacts {
                if let Some(art) = crew.artifacts.get(aid) {
                    let _ = writeln!(
                        out,
                        "- `{}` (`{}`, {}) — read via `zori crew artifact {}`",
                        art.id,
                        art.name,
                        format_bytes(art.bytes),
                        art.id
                    );
                }
            }
        }
        out.push('\n');
    }
    out.push_str("Continue your task using the received replies and artifacts.\n");
    out
}

fn render_recent_own_history(
    crew: &CrewState,
    member: &str,
    current_inv_id: &str,
    window: usize,
) -> Option<String> {
    if window == 0 {
        return None;
    }
    let completed: Vec<&CrewInvocation> = crew
        .invocations
        .iter()
        .rev()
        .filter(|inv| {
            inv.member == member
                && inv.id != current_inv_id
                && matches!(
                    inv.status,
                    InvocationStatus::Done
                        | InvocationStatus::Failed
                        | InvocationStatus::Stopped
                        | InvocationStatus::WaitingReply
                )
        })
        .take(window)
        .collect();
    if completed.is_empty() {
        return None;
    }
    let mut out = String::from("# Recent own history\n");
    let mut used = out.len();
    for inv in completed.into_iter().rev() {
        let summary = inv
            .result_message
            .as_deref()
            .and_then(|id| crew.message(id))
            .map(|m| clip_chars(&m.body, OWN_HISTORY_SUMMARY_MAX_CHARS))
            .or_else(|| {
                inv.error
                    .as_deref()
                    .map(|e| clip_chars(e, OWN_HISTORY_SUMMARY_MAX_CHARS))
            })
            .unwrap_or_else(|| "(no message)".to_string());
        let arts = if inv.artifacts.is_empty() {
            String::new()
        } else {
            format!(" (artifacts: {})", inv.artifacts.join(", "))
        };
        let ts = inv.ended_at.or(inv.started_at).unwrap_or(inv.queued_at);
        let line = format!(
            "- [{}, ts={}, from {}, status={}] {}{arts}\n",
            inv.id,
            ts,
            format_author(&inv.initiated_by),
            inv.status.as_str(),
            summary.replace('\n', " ")
        );
        if used + line.len() > OWN_HISTORY_MAX_BYTES {
            break;
        }
        used += line.len();
        out.push_str(&line);
    }
    out.push_str("\nFor deeper context, run `zori crew history` or `zori crew artifact <id>`.\n");
    Some(out)
}

fn render_chain_history(
    crew: &CrewState,
    chain_id: &str,
    trigger_message_id: &str,
) -> Option<String> {
    let prior: Vec<&CrewMessage> = crew
        .messages
        .iter()
        .filter(|m| m.chain_id == chain_id && m.id != trigger_message_id)
        .collect();
    if prior.is_empty() {
        return None;
    }
    let start = prior.len().saturating_sub(CHAIN_CONTEXT_MAX_MESSAGES);
    let mut out = String::from("### Prior messages in this chain\n");
    let mut used = out.len();
    for m in &prior[start..] {
        let to_str = if m.to.is_empty() {
            String::new()
        } else {
            format!(
                " -> {}",
                m.to.iter()
                    .map(|t| format_author(t))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let snippet = clip_chars(&m.body, CHAIN_CONTEXT_MSG_MAX_CHARS).replace('\n', " ");
        let line = format!(
            "- [{}] {} ({}{}): {}\n",
            m.id,
            format_author(&m.author),
            m.kind.as_str(),
            to_str,
            snippet
        );
        if used + line.len() > CHAIN_CONTEXT_MAX_BYTES {
            break;
        }
        used += line.len();
        out.push_str(&line);
    }
    Some(out)
}

/// Assemble the full prompt for a fresh session (first run, reset session, or
/// stateless/no-resume harness) following ADR §4.5(A).
#[allow(clippy::too_many_arguments)]
pub fn render_fresh_prompt(
    state: &RunState,
    flow: &Flow,
    task: &Task,
    conn: &Connector,
    inv: &CrewInvocation,
    cwd: &str,
    supervision: Option<&Settings>,
    session_mode: &str,
) -> Result<String> {
    let crew = state
        .crew
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing crew state"))?;
    let mut task_with_skills = task.clone();
    attach_crew_skill(flow, &mut task_with_skills);

    let mut sections: Vec<String> = Vec::new();

    // 1. Permanent member instructions (`task.in`).
    if !task.in_field.trim().is_empty() {
        sections.push(task.in_field.trim().to_string());
    }

    // 2. `# Zori crew context` via `src/team.rs` + Current request + Available artifacts.
    let mut ctx_block = team::build_crew_context(state, flow, &task.id, cwd, session_mode, |t| {
        crate::runner::connector_for(flow, t)
            .map(|c| is_member_read_only(flow, t, &c))
            .unwrap_or(t.read_only)
    })
    .map(|ctx| ctx.render_header_markdown())
    .unwrap_or_else(|| format!("# Zori crew context\nYou are `@{}`.\n", task.id));

    let chain = crew.chains.get(&inv.chain_id);
    let hops_used = chain.map_or(inv.hop_index, |c| c.autonomous_hops_used);
    let hops_limit = chain.map_or(
        ResolvedCrewConfig::from_flow(flow).max_autonomous_hops,
        |c| c.autonomous_hops_limit,
    );
    if let Some(note) = &inv.workspace_note {
        ctx_block.push_str("\n## Workspace\n");
        ctx_block.push_str(note);
        ctx_block.push('\n');
    }
    ctx_block.push_str("\n## Current request\n");
    let _ = writeln!(ctx_block, "- From: {}", format_author(&inv.initiated_by));
    let _ = writeln!(ctx_block, "- Kind: {}", inv.trigger.as_str());
    let _ = writeln!(
        ctx_block,
        "- Chain: `{}` (autonomous hops used: {hops_used}/{hops_limit})",
        inv.chain_id
    );
    let trigger_msg = crew.message(&inv.trigger_message);
    if let Some(reply_to) = trigger_msg.and_then(|m| m.reply_to.as_deref()) {
        let _ = writeln!(ctx_block, "- Reply-to: `{reply_to}`");
    }
    if let Some(chain_hist) = render_chain_history(crew, &inv.chain_id, &inv.trigger_message) {
        ctx_block.push('\n');
        ctx_block.push_str(&chain_hist);
    }
    ctx_block.push('\n');
    if inv.trigger == InvocationTrigger::AskResume {
        ctx_block.push_str(&render_ask_resume_body(crew, inv));
    } else if let Some(msg) = trigger_msg {
        ctx_block.push_str(msg.body.trim());
        ctx_block.push('\n');
    }

    if let Some(arts) = render_artifact_lines(crew, &inv.input_artifacts, "## Available artifacts")
    {
        ctx_block.push('\n');
        ctx_block.push_str(&arts);
    }
    sections.push(ctx_block.trim_end().to_string());

    // 3. `# Recent own history` (last K own invocations, bounded to <= 6 KiB).
    let window = crew.config.history_window;
    if let Some(hist) = render_recent_own_history(crew, &task.id, &inv.id, window) {
        sections.push(hist.trim_end().to_string());
    }

    // 4. `# Skill: zori-crew` + user skills (`skills::Resolver::for_flow`).
    let skill_names = skills::effective(flow, &task_with_skills);
    if !skill_names.is_empty() {
        let resolver = skills::Resolver::for_flow(flow);
        if let Some(block) = resolver.sections(&skill_names)? {
            sections.push(block);
        }
    }

    // 5. `# Output` if `task.out` is configured.
    if let Some(out) = task.out.as_deref().filter(|s| !s.trim().is_empty()) {
        sections.push(format!("# Output\n{}", out.trim()));
    }

    // 6. `# Operator communication protocol` (`ASK:` / `ASK_INLINE:`).
    if crate::watchdog::preamble_applies(conn) {
        if let Some(preamble) = supervision.and_then(crate::watchdog::preamble) {
            sections.push(preamble);
        }
    }

    Ok(sections.join("\n\n"))
}

/// Assemble the compact delta prompt for a native `ExecMode::Resume` turn (§4.5(B)).
pub fn render_resume_prompt(
    state: &RunState,
    flow: &Flow,
    inv: &CrewInvocation,
    cwd: &str,
) -> Result<String> {
    let crew = state
        .crew
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing crew state"))?;
    let chain = crew.chains.get(&inv.chain_id);
    let hops_used = chain.map_or(inv.hop_index, |c| c.autonomous_hops_used);
    let hops_limit = chain.map_or(
        ResolvedCrewConfig::from_flow(flow).max_autonomous_hops,
        |c| c.autonomous_hops_limit,
    );

    let mut out = String::new();
    if inv.trigger == InvocationTrigger::AskResume {
        let _ = writeln!(
            out,
            "# Crew replies to your consultation (chain: {}, hops: {hops_used}/{hops_limit})",
            inv.chain_id
        );
        out.push('\n');
        out.push_str(&render_ask_resume_body(crew, inv));
    } else {
        out.push_str("# Incoming crew message\n");
        let _ = writeln!(
            out,
            "From: {} (kind: {}, chain: {}, hops: {hops_used}/{hops_limit}, msg: {})",
            format_author(&inv.initiated_by),
            inv.trigger.as_str(),
            inv.chain_id,
            inv.trigger_message
        );
        let _ = writeln!(out, "Working directory: {cwd}");
        if let Some(note) = &inv.workspace_note {
            out.push_str("\n## Workspace\n");
            out.push_str(note);
            out.push('\n');
        }
        if let Some(msg) = crew.message(&inv.trigger_message) {
            if let Some(reply_to) = &msg.reply_to {
                if let Some(orig) = crew.message(reply_to) {
                    let _ = writeln!(
                        out,
                        "In reply to `{}` ({}): {}",
                        orig.id,
                        format_author(&orig.author),
                        clip_chars(&orig.body, 300).replace('\n', " ")
                    );
                }
            }
            out.push('\n');
            out.push_str(msg.body.trim());
            out.push('\n');
        }
        if let Some(updates) = &inv.team_updates {
            out.push('\n');
            out.push_str(updates);
        }
        if let Some(arts) =
            render_artifact_lines(crew, &inv.input_artifacts, "\n## Attached artifacts")
        {
            out.push_str(&arts);
        }
    }
    Ok(out.trim_end().to_string())
}

/// Sorted `id`/`role` list of every Crew member.
pub fn roster_of(state: &RunState) -> Vec<CrewRosterEntry> {
    let mut roster: Vec<CrewRosterEntry> = state
        .nodes
        .iter()
        .map(|(id, n)| CrewRosterEntry {
            id: id.clone(),
            role: n.role.clone(),
        })
        .collect();
    roster.sort();
    roster
}

/// `## Team updates`: what changed in the crew since `member` last saw it.
/// `None` when there is nothing to report (or no earlier turn).
pub fn roster_delta(
    seen: &[CrewRosterEntry],
    roster: &[CrewRosterEntry],
    member: &str,
) -> Option<String> {
    let current: Vec<&CrewRosterEntry> = roster.iter().filter(|e| e.id != member).collect();
    let before: Vec<&CrewRosterEntry> = seen.iter().filter(|e| e.id != member).collect();
    let label = |e: &CrewRosterEntry| match e.role.as_deref().filter(|r| !r.trim().is_empty()) {
        Some(role) => format!("@{} ({})", e.id, role),
        None => format!("@{}", e.id),
    };
    let mut lines = Vec::new();
    for entry in &current {
        match before.iter().find(|e| e.id == entry.id) {
            None => lines.push(format!("+ {}", label(entry))),
            Some(old) if old.role != entry.role => {
                lines.push(match old.role.as_deref().filter(|r| !r.trim().is_empty()) {
                    Some(role) => format!("~ {} (previously {role})", label(entry)),
                    None => format!("~ {} (previously without a role)", label(entry)),
                });
            }
            Some(_) => {}
        }
    }
    for entry in &before {
        if !current.iter().any(|e| e.id == entry.id) {
            lines.push(format!("- {}", label(entry)));
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "## Team updates\n{}",
        lines.iter().map(|l| format!("- {l}\n")).collect::<String>()
    ))
}

/// Detect safe MIME type for a Crew artifact file (§4.2.3).
pub fn crew_artifact_mime(name: &str, bytes: &[u8]) -> &'static str {
    let prefix = &bytes[..bytes.len().min(4096)];
    let valid_utf8 = match std::str::from_utf8(prefix) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    };
    if !valid_utf8 {
        return "application/octet-stream";
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        "text/markdown; charset=utf-8"
    } else if lower.ends_with(".diff") || lower.ends_with(".patch") {
        "text/x-diff; charset=utf-8"
    } else if lower.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if lower.ends_with(".yml") || lower.ends_with(".yaml") {
        "text/yaml; charset=utf-8"
    } else {
        "text/plain; charset=utf-8"
    }
}

/// Register a file on disk inside `<run_dir>` as a [`CrewArtifact`].
#[allow(clippy::too_many_arguments)]
pub fn build_artifact_record(
    id: String,
    name: String,
    rel_path: String,
    kind: &str,
    bytes: &[u8],
    member: &str,
    invocation_id: &str,
    attempt_nonce: &str,
    description: Option<String>,
    created_at: u64,
) -> CrewArtifact {
    CrewArtifact {
        id,
        mime: crew_artifact_mime(&name, bytes).to_string(),
        name,
        path: rel_path,
        kind: kind.to_string(),
        bytes: bytes.len() as u64,
        sha256: crate::artifacts::sha256_hex(bytes),
        member: member.to_string(),
        invocation_id: invocation_id.to_string(),
        attempt_nonce: attempt_nonce.to_string(),
        description,
        created_at,
    }
}
