//! The supervisor: inspects every finished attempt and decides what zori does
//! next — nudge the same session, re-run from scratch, park a question for the
//! operator (or answer it canned in unattended mode), or accept the result.
//!
//! Born of the first real overnight `zori-review` (2026-11-17): one node
//! looped "Continuing…" until its context died and ended in a
//! `<response clipped>` marker with exit 0, two others died on a timeout kill
//! and a crash — and the only recourse was a human in the morning. The
//! watchdog turns each of those into an automatic next step, bounded by
//! budgets so it can never burn the night in a loop of its own.
//!
//! The pieces:
//!   * [`Settings::resolve`] — flow block ⊕ task block ⊕ defaults.
//!   * [`preamble`] — the protocol section mixed into agent prompts (the
//!     `ASK:` convention, or its "nobody will answer" unattended variant).
//!   * [`judge`] — a pure verdict over one attempt's facts.
//!   * The action loop itself lives in `runner::TrackedRun::exec` (it needs
//!     sessions, mailboxes and artifacts); everything decidable without them
//!     is here so it is unit-testable.

pub(crate) mod activity;

use crate::config::{Flow, Task, Watchdog};

/// Marker a harness prints when it cut the reply short (budget/context
/// exhaustion). The incident output literally contained `<response clipped>`.
const CLIPPED_MARKER: &str = "<response clipped";

/// Line-start marker of a question to the operator, per the mixed protocol.
const ASK_PREFIX: &str = "ASK:";

/// Fully-resolved supervision settings: every `Option` folded to its default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub extend_on_progress: bool,
    /// Overnight mode: "don't ask" preamble + canned auto-answer.
    pub unattended: bool,
    /// Teach the agent the `ASK:` convention (and honour it).
    pub ask: bool,
    /// Auto-continue budget for unfinished replies (clipped/empty).
    pub nudges: u32,
    /// From-scratch retry budget for failed attempts.
    pub retry: u32,
    /// How long a parked question waits for the operator (0 = forever).
    pub ask_timeout_secs: u64,
}

impl Settings {
    /// What applies when no `watchdog:` block exists anywhere: the
    /// supervisor is ON with bounded budgets (the owner's call — the
    /// automation should work without ceremony; `nudges: 0, retry: 0,
    /// ask: false` switches it off).
    pub fn defaults() -> Self {
        Settings {
            extend_on_progress: true,
            unattended: false,
            ask: true,
            nudges: 1,
            retry: 1,
            ask_timeout_secs: 0,
        }
    }

    /// Flow-level block first, then task-level overrides on top (each `Some`
    /// wins; the last writer is the task). Absent blocks → defaults.
    pub fn resolve(flow: Option<&Watchdog>, task: Option<&Watchdog>) -> Self {
        let mut s = Settings::defaults();
        let mut apply = |w: &Watchdog| {
            if let Some(v) = w.unattended {
                s.unattended = v;
            }
            if let Some(v) = w.ask {
                s.ask = v;
            }
            if let Some(v) = w.nudges {
                s.nudges = v;
            }
            if let Some(v) = w.retry {
                s.retry = v;
            }
            if let Some(v) = w.ask_timeout_secs {
                s.ask_timeout_secs = v;
            }
        };
        if let Some(w) = flow {
            apply(w);
        }
        if let Some(w) = task {
            apply(w);
        }
        // Preserve the existing all-off watchdog configuration.
        s.extend_on_progress = task
            .and_then(|w| w.extend_on_progress)
            .or_else(|| flow.and_then(|w| w.extend_on_progress))
            .unwrap_or(s.ask || s.nudges > 0 || s.retry > 0);
        s
    }

    /// Settings for a task inside a flow (the common call site).
    pub fn for_task(flow: &Flow, task: &Task) -> Self {
        Self::resolve(flow.watchdog.as_ref(), task.watchdog.as_ref())
    }
}

/// Coarse cause of a failed attempt. The class is deliberately small and
/// stable: scheduling, retry policy, failover and the UI all need the same
/// machine-readable distinction instead of grepping stderr in several places.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// Provider-side usage quota/budget was exhausted.
    ProviderQuota,
    /// The provider account/org/subscription cannot serve the request.
    ProviderAccount,
    /// The model/provider refused the content on policy grounds.
    ContentPolicy,
    /// The run or harness configuration is wrong; another model will hit it too.
    Config,
    /// Workspace preparation/inheritance failed (notably a patch conflict).
    Workspace,
    /// The attempt hit zori's timeout.
    Timeout,
    /// A network/server/stream failure that can plausibly succeed on retry.
    Transient,
    /// The process failed without a more specific recognized cause.
    Crash,
    /// The agent stopped before producing a usable answer.
    Incomplete,
    /// The operator or zori shutdown stopped the attempt.
    Stopped,
}

impl FailureClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderQuota => "provider_quota",
            Self::ProviderAccount => "provider_account",
            Self::ContentPolicy => "content_policy",
            Self::Config => "config",
            Self::Workspace => "workspace",
            Self::Timeout => "timeout",
            Self::Transient => "transient",
            Self::Crash => "crash",
            Self::Incomplete => "incomplete",
            Self::Stopped => "stopped",
        }
    }

    /// Whether a from-scratch retry on the same harness/model has a plausible
    /// chance. Quota/account/content/config/workspace failures are deterministic
    /// on that pair (or need an operator), so spending watchdog retry there only
    /// burns quota and time.
    pub fn allows_same_pair_retry(self) -> bool {
        matches!(self, Self::Transient | Self::Timeout | Self::Crash)
    }

    /// Short operator-facing explanation used in handoff briefs.
    pub fn explanation(self) -> &'static str {
        match self {
            Self::ProviderQuota => {
                "the agent was cut off by the provider quota, not by a problem in the task"
            }
            Self::ProviderAccount => {
                "the provider account or subscription cannot serve this harness"
            }
            Self::ContentPolicy => {
                "the provider refused the content; rephrase or narrow the approach"
            }
            Self::Config => "the run or harness configuration needs an operator fix",
            Self::Workspace => {
                "the preserved workspace or dependency patches need an operator decision"
            }
            Self::Timeout => "the attempt exceeded its time budget",
            Self::Transient => "the provider or stream failed transiently",
            Self::Crash => "the harness exited without a more specific diagnosis",
            Self::Incomplete => "the agent stopped before completing its answer",
            Self::Stopped => "the attempt was stopped deliberately",
        }
    }
}

/// Machine-readable failure provenance attached to one attempt and retained
/// as the node's latest failure. `retry_after` is Unix seconds when the
/// provider text exposes a reset time. Relative hints are exact; clock-only
/// hints are interpreted in the host's local zone and rolled to the next day.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FailureInfo {
    pub class: FailureClass,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<u64>,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

fn clean_failure_summary(text: &str) -> String {
    let summary = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("attempt failed")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    const MAX: usize = 240;
    if summary.chars().count() <= MAX {
        summary
    } else {
        let mut out: String = summary.chars().take(MAX.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn parse_reset_clock(rest: &str) -> Option<(u64, u64)> {
    let bytes = rest.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    if pos == 0 || pos > 2 {
        return None;
    }
    let mut hour: u64 = rest[..pos].parse().ok()?;
    let mut minute = 0;
    if bytes.get(pos) == Some(&b':') {
        let start = pos + 1;
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        if end != start + 2 {
            return None;
        }
        minute = rest[start..end].parse().ok()?;
        pos = end;
    }
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    let meridiem = rest
        .get(pos..pos + 2)
        .filter(|raw| raw.eq_ignore_ascii_case("am") || raw.eq_ignore_ascii_case("pm"));
    if let Some(raw) = meridiem {
        if hour == 0 || hour > 12 {
            return None;
        }
        if raw.eq_ignore_ascii_case("am") {
            if hour == 12 {
                hour = 0;
            }
        } else if hour != 12 {
            hour += 12;
        }
    }
    if hour >= 24 || minute >= 60 {
        return None;
    }
    Some((hour, minute))
}

fn local_seconds_into_day(now: u64) -> u64 {
    let raw = now.min(libc::time_t::MAX as u64) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&raw, &mut tm) }.is_null() {
        return now % 86_400;
    }
    (tm.tm_hour as u64) * 3_600 + (tm.tm_min as u64) * 60 + tm.tm_sec as u64
}

fn retry_after_from(text: &str, now: u64) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    for marker in ["resets at ", "reset at "] {
        let Some(pos) = lower.find(marker) else {
            continue;
        };
        let rest = &lower[pos + marker.len()..];
        let Some((hour, minute)) = parse_reset_clock(rest) else {
            continue;
        };
        // Provider messages rarely carry a date or an explicit zone. Interpret
        // the clock in the host's local zone (the zone the CLI usually prints)
        // and roll to tomorrow when today's reset time has already passed.
        // Across a DST transition this is approximate by the transition offset.
        let day_start = now.saturating_sub(local_seconds_into_day(now));
        let mut at = day_start
            .saturating_add(hour.saturating_mul(3_600))
            .saturating_add(minute.saturating_mul(60));
        if at <= now {
            at = at.saturating_add(86_400);
        }
        return Some(at);
    }
    for marker in ["resets in ", "reset in ", "try again in "] {
        let Some(pos) = lower.find(marker) else {
            continue;
        };
        let rest = &lower[pos + marker.len()..];
        if let Some(secs) = parse_compact_duration(rest) {
            return Some(now.saturating_add(secs));
        }
    }
    None
}

/// Parse a provider reset delay: `2 hours`, `1h30m`, `36h30m38s`, `45m`,
/// or a bare `30` (seconds, matching the historical fallback). Scans
/// `<number><unit>` pairs left to right and sums them, so `1 hour 30
/// minutes` and `1h30m` both work. Returns `None` when the text does not
/// start with a number.
fn parse_compact_duration(rest: &str) -> Option<u64> {
    let bytes = rest.as_bytes();
    let mut i = 0;
    let mut total: u64 = 0;
    let mut matched = false;
    loop {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() || !bytes[i].is_ascii_digit() {
            break;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let Ok(amount) = rest[start..i].parse::<u64>() else {
            break;
        };
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        let ustart = j;
        while j < bytes.len() && bytes[j].is_ascii_alphabetic() {
            j += 1;
        }
        let unit = &rest[ustart..j].to_ascii_lowercase();
        let secs = if unit.is_empty() {
            // A bare number keeps the historical seconds reading, but only
            // as the final token — `1.5 hours` must not degrade to 1s.
            if bytes[j..].iter().any(|b| b.is_ascii_digit()) {
                break;
            }
            amount
        } else if unit.starts_with('h') {
            amount.saturating_mul(3_600)
        } else if unit.starts_with('m') {
            amount.saturating_mul(60)
        } else if unit.starts_with('s') {
            amount
        } else if unit.starts_with('d') {
            amount.saturating_mul(86_400)
        } else {
            break;
        };
        total = total.saturating_add(secs);
        matched = true;
        i = j;
    }
    matched.then_some(total)
}

fn has_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Classify one failed attempt from process facts, stream diagnostics and the
/// harness stderr. The patterns are intentionally case-insensitive and mostly
/// harness-independent: providers recycle the same wording across CLIs, while
/// harness-specific lines below come from real zori runs.
pub fn classify_failure(
    harness: &str,
    model: Option<&str>,
    exit_code: Option<i32>,
    timed_out: bool,
    stream_error: Option<&str>,
    stderr: &str,
    verdict: &Verdict,
) -> Option<FailureInfo> {
    if matches!(verdict, Verdict::Ok | Verdict::Ask(_)) {
        return None;
    }
    let mut evidence = String::new();
    if let Some(stream) = stream_error {
        evidence.push_str(stream);
        evidence.push('\n');
    }
    evidence.push_str(stderr);
    if let Verdict::Retry(reason) = verdict {
        evidence.push('\n');
        evidence.push_str(reason);
    }
    let lower = evidence.to_ascii_lowercase();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let retry_after = retry_after_from(&lower, now);

    let class = if matches!(verdict, Verdict::Stopped) {
        FailureClass::Stopped
    } else if timed_out {
        FailureClass::Timeout
    } else if has_any(
        &lower,
        &[
            "patch-conflict",
            "patch conflict",
            "conflict applying",
            "failed to apply patch",
        ],
    ) {
        FailureClass::Workspace
    } else if has_any(
        &lower,
        &[
            "usage limit",
            "weekly limit exhausted",
            "monthly limit exhausted",
            "insufficient_quota",
            "third-party quota",
            "third-party usage limit",
            "quota exhausted",
            "quota reached",
        ],
    ) || (lower.contains("429") && lower.contains("reset"))
    {
        FailureClass::ProviderQuota
    } else if has_any(
        &lower,
        &[
            "organization can't receive replies",
            "organisation can't receive replies",
            "disabled claude subscription access",
            "subscription access",
            "subscription disabled",
            "login required",
            "not logged in",
            "authentication required",
            "authentication failed",
            "invalid api key",
            "unauthorized",
        ],
    ) {
        FailureClass::ProviderAccount
    } else if has_any(
        &lower,
        &[
            "content flagged",
            "flagged for possible",
            "content_policy",
            "content policy",
            "safety policy",
        ],
    ) {
        FailureClass::ContentPolicy
    } else if has_any(
        &lower,
        &[
            "ended its turn without a response",
            "coddy reached agent.max_turns",
            "summary reports unfinished work",
            "unfinished reply",
        ],
    ) || matches!(
        verdict,
        Verdict::Nudge(_) | Verdict::CoddyStepLimit(_) | Verdict::Incomplete
    ) {
        FailureClass::Incomplete
    } else if has_any(
        &lower,
        &[
            "not inside a git repository",
            "not a git repository",
            "no api key",
            "no such file or directory",
            "unknown reference",
            "unresolved input",
            "failed to spawn",
            "error spawning",
            "driver error",
        ],
    ) {
        FailureClass::Config
    } else if stream_error.is_some()
        || has_any(
            &lower,
            &[
                "connection lost",
                "connection reset",
                "stream disconnected",
                "unexpected server error",
                "internal server error",
                "bad gateway",
                "service unavailable",
                "gateway timeout",
                "502",
                "503",
                "504",
                "rate limit exceeded",
            ],
        )
    {
        FailureClass::Transient
    } else {
        let _ = exit_code;
        FailureClass::Crash
    };

    let summary_source = stream_error.unwrap_or(stderr);
    Some(FailureInfo {
        class,
        summary: clean_failure_summary(if summary_source.trim().is_empty() {
            match verdict {
                Verdict::Retry(reason) => reason.as_str(),
                _ => class.explanation(),
            }
        } else {
            summary_source
        }),
        retry_after,
        harness: harness.to_string(),
        model: model.filter(|m| !m.trim().is_empty()).map(str::to_string),
    })
}

/// Classify a driver-level failure that never reached a harness process
/// (workspace preparation, prompt rendering, argv planning).
pub fn classify_driver_failure(
    harness: &str,
    model: Option<&str>,
    error: &anyhow::Error,
) -> FailureInfo {
    let text = format!("{error:#}");
    classify_failure(
        harness,
        model,
        None,
        false,
        None,
        &text,
        &Verdict::Retry(text.clone()),
    )
    .unwrap_or_else(|| FailureInfo {
        class: FailureClass::Crash,
        summary: clean_failure_summary(&text),
        retry_after: None,
        harness: harness.to_string(),
        model: model.map(str::to_string),
    })
}

/// Why a reply deserves a nudge: the same session continues with
/// [`nudge_text`] as the next message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NudgeKind {
    /// The reply carries a clip marker — the model never got to finish.
    Clipped,
    /// Exit 0 but the reply is empty — nothing flowed downstream.
    Empty,
    /// The entire reply consists of a progress placeholder.
    Progress,
}

/// What the supervisor concludes about one finished attempt. Pure facts →
/// nature of the problem; budgets and session capabilities are applied by the
/// loop, not here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Nothing suspicious — accept the attempt.
    Ok,
    /// The reply looks unfinished; continue the SAME session.
    Nudge(NudgeKind),
    /// Coddy stopped mid-task at the per-turn step cap, even if it exited 0.
    CoddyStepLimit(u64),
    /// The summary reports unfinished work. Preserve it for the operator.
    Incomplete,
    /// The agent asked the operator something (the payload after `ASK:`).
    Ask(String),
    /// The attempt failed in a way worth one more from-scratch try
    /// (timeout, non-zero exit). Deterministic driver errors never reach
    /// `judge` — they error out before an attempt exists.
    Retry(String),
    /// The operator stopped the node (or the whole run): the attempt is
    /// settled `Stopped` — never a failure, never retried, never gated.
    Stopped,
}

/// The print CLI writes its own stop notice to stderr. The number is configurable.
fn coddy_step_limit(stderr: &str) -> Option<u64> {
    stderr.lines().find_map(|line| {
        let notice = line.trim().strip_prefix("Stopped after ")?;
        let (count, _) = notice.split_once(" steps, the step limit set by agent.max_turns.")?;
        count.parse().ok()
    })
}

pub const CODDY_SUMMARY: &str = "From the history of this session, give the final result of the \
    original task in one message, without tool calls or new actions. Keep the requested output \
    format. State what was done and which checks actually passed. If the task is unfinished or the \
    result cannot be confirmed, start your reply with ZORI_INCOMPLETE on its own line and list \
    what remains.";

pub fn coddy_verdict(facts: &Attempt, stderr: &str, summarizing: bool) -> Option<Verdict> {
    if !facts.success {
        return None;
    }
    if let Some(steps) = coddy_step_limit(stderr) {
        return Some(Verdict::CoddyStepLimit(steps));
    }
    let first_line = facts.reply.trim_start().lines().next().map(str::trim_end);
    if summarizing && (first_line == Some("ZORI_INCOMPLETE") || ask_of(facts.reply).is_some()) {
        return Some(Verdict::Incomplete);
    }
    None
}

/// Facts of one finished attempt, as the driver knows them.
#[derive(Debug, Clone)]
pub struct Attempt<'a> {
    /// The reply that would flow downstream (parsed agent text or stdout).
    pub reply: &'a str,
    /// Child exited 0.
    pub success: bool,
    /// The deadline killed the child (exit code is a signal, or none).
    pub timed_out: bool,
    pub exit_code: Option<i32>,
}

/// Judge one attempt. Failure outranks everything (a question in the output
/// of a crashed process is not a question); the ask protocol outranks
/// finish-suspicion (a clipped reply asking something still gets its answer
/// first — the nudge may come after, on the reply to the answer).
pub fn judge(a: &Attempt, ask_protocol: bool) -> Verdict {
    if !a.success {
        let reason = if a.timed_out {
            "timed out".to_string()
        } else {
            match a.exit_code {
                Some(c) => format!("exit {c}"),
                None => "no exit status".to_string(),
            }
        };
        return Verdict::Retry(reason);
    }
    if ask_protocol {
        if let Some(q) = ask_of(a.reply) {
            return Verdict::Ask(q);
        }
    }
    // The harness can append a preview-file reference after its marker.
    if a.reply
        .lines()
        .any(|line| line.trim_start().starts_with(CLIPPED_MARKER))
        || a.reply.trim_end().ends_with("<response clipped>")
    {
        return Verdict::Nudge(NudgeKind::Clipped);
    }
    if a.reply.trim().is_empty() {
        return Verdict::Nudge(NudgeKind::Empty);
    }
    // The word list stays multilingual on purpose: agents keep replying in
    // the operator's language, and a progress loop is a loop in any of them.
    if a.reply.lines().filter(|l| !l.trim().is_empty()).all(|l| {
        matches!(
            l.trim()
                .trim_end_matches(['.', '…'])
                .to_lowercase()
                .as_str(),
            "продолжаю" | "continuing" | "working on it"
        )
    }) {
        return Verdict::Nudge(NudgeKind::Progress);
    }
    // Only standalone diagnostics. Reports discussing an earlier outage
    // or quoting an error alongside a deliverable must pass through.
    let diagnostic = a.reply.trim().trim_end_matches('.').to_ascii_lowercase();
    if matches!(
        diagnostic.as_str(),
        "connection lost"
            | "connection reset by peer"
            | "stream disconnected before completion"
            | "rate limit exceeded"
            | "usage limit exceeded"
            | "insufficient_quota"
            | "429 too many requests"
    ) {
        return Verdict::Retry(a.reply.trim().to_string());
    }
    Verdict::Ok
}

/// OpenCode can finish the answer and then exit 1 on an earlier interactive tool
/// cancellation. Only the final step's text is evidence of a usable answer.
pub fn accept_opencode_report(facts: &Attempt, events: &crate::connectors::OpencodeEvent) -> bool {
    events.stopped
        && events.error.is_none()
        && events.late_input_error.is_some()
        && !facts.timed_out
        && matches!(facts.exit_code, Some(0 | 1))
        && judge(
            &Attempt {
                success: true,
                ..*facts
            },
            true,
        ) == Verdict::Ok
}

/// The first standalone blocking or inline question outside a fenced example.
pub fn ask_of(reply: &str) -> Option<String> {
    let mut fence = None;
    reply
        .lines()
        .find_map(|line| protocol_line(line, &mut fence).map(str::to_owned))
}

/// A marker inside an example code block is part of the answer.
pub fn protocol_line<'a>(line: &'a str, fence: &mut Option<char>) -> Option<&'a str> {
    let line = line.trim();
    if line.starts_with("```") || line.starts_with("~~~") {
        let marker = line.chars().next();
        if fence.is_none() {
            *fence = marker;
        } else if *fence == marker {
            *fence = None;
        }
        return None;
    }
    if fence.is_some() {
        return None;
    }
    let payload = line
        .strip_prefix(ASK_PREFIX)
        .or_else(|| line.strip_prefix("ASK_INLINE:"))?;
    (!payload.trim().is_empty()).then_some(line)
}

/// One protocol line. Plain ASK questions from older flows remain valid.
pub fn question_line(line: &str) -> Option<crate::state::OperatorQuestion> {
    #[derive(serde::Deserialize)]
    struct Payload {
        question: String,
        #[serde(default)]
        options: Vec<String>,
    }
    let line = line.trim();
    let (payload, inline) = if let Some(q) = line.strip_prefix("ASK_INLINE:") {
        (q.trim(), true)
    } else {
        (line.strip_prefix(ASK_PREFIX)?.trim(), false)
    };
    let (text, options) = match serde_json::from_str::<Payload>(payload) {
        Ok(p) => (p.question, p.options),
        Err(_) => (payload.to_owned(), Vec::new()),
    };
    if text.trim().is_empty() {
        return None;
    }
    Some(crate::state::OperatorQuestion {
        id: 0,
        text,
        options,
        inline,
        answer: None,
        closed: false,
    })
}

/// The message a nudge continues the session with. Deliberately orders the
/// model to STOP working and produce the final answer: the incident pattern
/// was a model "Continuing"-ing itself into context death — a naive "continue"
/// nudge would feed exactly that loop.
pub fn nudge_text(kind: NudgeKind) -> &'static str {
    match kind {
        NudgeKind::Clipped => {
            "⚠ Your previous reply was cut off (output/context limit). \
             Do NOT re-read files or resume the work from where it stopped: immediately produce the \
             final answer as one message — a compact summary of what was done, plus the result. If \
             anything is still undone, list the gaps in a short list at the end."
        }
        NudgeKind::Progress => "The reply contains only a progress message. Finish the task and produce the result.",
        NudgeKind::Empty => {
            "⚠ Your previous reply is empty. Answer the task in one message — completely and without questions."
        }
    }
}

/// The canned answer an unattended run gives a question that slipped through
/// despite the "don't ask" preamble.
pub const AUTO_ANSWER: &str = "This run is unattended, nobody will answer. \
     Proceed at your own discretion: make reasonable assumptions and finish the task. \
     List every assumption you made in your final answer.";

/// How many canned answers an unattended run gives before the question is
/// left in the output as-is (bounding an ask-looping model).
pub const AUTO_ANSWERS_MAX: u32 = 2;

/// The section mixed into an agent task's prompt, as the last block. `None`
/// when the protocol is fully off (`ask: false` and not `unattended`) — e.g.
/// flows whose prompts must stay byte-exact.
pub fn preamble(s: &Settings) -> Option<String> {
    if s.unattended {
        Some(
            "# Operator communication protocol\n\n\
             This run is unattended (batch/overnight): ask no questions and wait for no answers. \
             If information is missing, make a reasonable assumption and continue; list every \
             assumption in your final answer."
                .into(),
        )
    } else if s.ask {
        Some(
            "# Operator communication protocol\n\n\
             If you cannot proceed without the operator's decision, write `ASK: <question>` on its \
             own line and end your turn. For a clarification while you keep working, write a \
             separate line prefixed with `ASK_INLINE: ` and continue with the independent work. \
             After either prefix you may pass JSON like {\"question\":\"Which format?\",\"options\":[\"JSON\",\"CSV\"]}. \
             Write questions as a plain message, with no code block and no interactive tool call. \
             At the end of your turn, wait for answers through zori: end the message, the answers \
             arrive in the next turn."
                .into(),
        )
    } else {
        None
    }
}

/// Only CLIs with a conversation contract receive operator instructions.
pub fn preamble_applies(conn: &crate::connectors::Connector) -> bool {
    conn.is_agent && crate::connectors::steerable(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(reply: &str) -> Attempt<'_> {
        Attempt {
            reply,
            success: true,
            timed_out: false,
            exit_code: Some(0),
        }
    }

    #[test]
    fn opencode_late_cancel_requires_a_finished_usable_report() {
        let start = r#"{"type":"step_start"}"#;
        let text = r#"{"type":"text","part":{"type":"text","text":"Final report"}}"#;
        let stop = r#"{"type":"step_finish","part":{"reason":"stop"}}"#;
        let cancel = r#"{"type":"error","error":{"message":"Cancelled a request for input this run cannot answer: Web Search"}}"#;
        let fatal = r#"{"type":"error","error":{"message":"connection lost"}}"#;
        for (events, usable) in [
            (vec![start, text, stop, cancel], true),
            (vec![start, text, cancel], false),
            (vec![start, text, stop, fatal, cancel], false),
            (vec![cancel, start, text, stop], false),
            (vec![start, text, stop, start, stop, cancel], false),
        ] {
            let ev = crate::connectors::parse_opencode_jsonl(&events.join("\n"));
            let reply = ev.agent_texts[ev.final_step_start..].join("\n");
            let facts = Attempt {
                reply: &reply,
                success: false,
                timed_out: false,
                exit_code: Some(1),
            };
            assert_eq!(accept_opencode_report(&facts, &ev), usable);
            for incomplete in [
                "",
                "Continuing…",
                "<response clipped>",
                "ASK: help",
                "connection lost",
            ] {
                assert!(!accept_opencode_report(
                    &Attempt {
                        reply: incomplete,
                        ..facts
                    },
                    &ev
                ));
            }
            assert!(!accept_opencode_report(
                &Attempt {
                    timed_out: true,
                    ..facts
                },
                &ev
            ));
            assert!(!accept_opencode_report(
                &Attempt {
                    exit_code: Some(7),
                    ..facts
                },
                &ev
            ));
        }
    }

    #[test]
    fn defaults_switch_the_supervisor_on() {
        let d = Settings::defaults();
        assert_eq!(d, Settings::resolve(None, None));
        assert_eq!(
            d,
            Settings {
                extend_on_progress: true,
                unattended: false,
                ask: true,
                nudges: 1,
                retry: 1,
                ask_timeout_secs: 0
            }
        );
    }

    #[test]
    fn task_overrides_flow_overrides_defaults() {
        let flow = Watchdog {
            extend_on_progress: Some(false),
            unattended: Some(true),
            ask: Some(true),
            nudges: Some(2),
            retry: Some(0),
            ask_timeout_secs: Some(600),
        };
        let s = Settings::resolve(Some(&flow), None);
        assert!(!s.extend_on_progress);
        assert!(
            s.unattended && s.ask && s.nudges == 2 && s.retry == 0 && s.ask_timeout_secs == 600
        );

        // The task restates one knob; the rest inherit from the flow.
        let task = Watchdog {
            unattended: Some(false),
            ..Default::default()
        };
        let s = Settings::resolve(Some(&flow), Some(&task));
        assert!(!s.unattended, "task wins over flow");
        assert_eq!(s.nudges, 2, "unset fields inherit the flow block");
        assert_eq!(s.retry, 0);

        // Task-only: everything else stays default.
        let task = Watchdog {
            nudges: Some(3),
            ..Default::default()
        };
        let s = Settings::resolve(None, Some(&task));
        assert_eq!((s.nudges, s.retry, s.ask), (3, 1, true));
    }

    #[test]
    fn judge_spots_every_pathology() {
        // The incident verbatim: exit 0, clipped marker in the reply.
        let v = judge(&attempt("Continuing…\n<response clipped>"), true);
        assert_eq!(v, Verdict::Nudge(NudgeKind::Clipped));

        // Empty reply on success.
        assert_eq!(
            judge(&attempt("  \n"), true),
            Verdict::Nudge(NudgeKind::Empty)
        );

        // A question, per the protocol.
        let v = judge(
            &attempt("Ready to draft the plan.\nASK: which reply format?"),
            true,
        );
        assert_eq!(v, Verdict::Ask("ASK: which reply format?".into()));

        // With the protocol off the same text is just… text.
        let v = judge(&attempt("ASK: which reply format?"), false);
        assert_eq!(v, Verdict::Ok);

        // Failures outrank questions and clips.
        let a = Attempt {
            reply: "ASK: what?\n<response clipped>",
            success: false,
            timed_out: false,
            exit_code: Some(1),
        };
        assert_eq!(judge(&a, true), Verdict::Retry("exit 1".into()));
        let a = Attempt {
            reply: "",
            success: false,
            timed_out: true,
            exit_code: None,
        };
        assert_eq!(judge(&a, true), Verdict::Retry("timed out".into()));

        assert_eq!(
            judge(&attempt("Continuing…\nContinuing…"), true),
            Verdict::Nudge(NudgeKind::Progress)
        );
        // Agents keep replying in the operator's language; the Russian loop
        // word of the original incident stays detected.
        assert_eq!(
            judge(&attempt("Продолжаю…\nПродолжаю…"), true),
            Verdict::Nudge(NudgeKind::Progress)
        );
        assert_eq!(
            judge(&attempt("connection lost"), true),
            Verdict::Retry("connection lost".into())
        );
        assert_eq!(
            judge(
                &attempt("Investigated connection lost. Reconnect test passes."),
                true
            ),
            Verdict::Ok
        );
        assert_eq!(judge(&attempt("Continuing…\nDone."), true), Verdict::Ok);

        assert_eq!(
            judge(
                &attempt("Fixed handling of `<response clipped>`. Tests pass."),
                true
            ),
            Verdict::Ok
        );
        assert_eq!(
            judge(
                &attempt("Partial\n<response clipped><entry>Preview omitted"),
                true
            ),
            Verdict::Nudge(NudgeKind::Clipped)
        );

        // Healthy reply.
        assert_eq!(
            judge(&attempt("Done: 3 edits, tests green."), true),
            Verdict::Ok
        );
    }

    #[test]
    fn ask_of_takes_the_first_ask_line_only() {
        let r = "header\n  ASK: first question?\nbody\nASK: second one?";
        assert_eq!(ask_of(r).as_deref(), Some("ASK: first question?"));
        assert_eq!(ask_of("no questions here"), None);
        // `TASK:` and friends are not asks; the marker is case-sensitive.
        assert_eq!(ask_of("ask: lowercase?"), None);
        assert_eq!(ask_of("TASK: not a question"), None);
        assert_eq!(ask_of("```text\nASK_INLINE: example\n```"), None);
        assert_eq!(ask_of("ASK_INLINE:   "), None);
        assert_eq!(
            ask_of("ASK_INLINE: which format?").as_deref(),
            Some("ASK_INLINE: which format?")
        );
    }

    #[test]
    fn preamble_variants() {
        let ask = preamble(&Settings::defaults()).expect("ask protocol is on by default");
        assert!(
            ask.contains("ASK: "),
            "the convention must be taught: {ask}"
        );

        let night = preamble(&Settings {
            unattended: true,
            ..Settings::defaults()
        })
        .unwrap();
        assert!(night.contains("unattended"), "{night}");
        assert!(
            !night.contains("ASK: "),
            "unattended must not invite questions: {night}"
        );

        assert!(preamble(&Settings {
            ask: false,
            ..Settings::defaults()
        })
        .is_none());
    }

    #[test]
    fn failure_classification_matches_the_real_provider_corpus() {
        let cases: &[(&str, &str, FailureClass)] = &[
            (
                "codex",
                "You’ve hit your usage limit. Your limit will reset at 18:00 UTC.",
                FailureClass::ProviderQuota,
            ),
            (
                "codex",
                "Usage limit reached for 5 hour. Your limit will reset at 18:00 UTC.",
                FailureClass::ProviderQuota,
            ),
            (
                "opencode",
                "Weekly Limit Exhausted: please upgrade or wait for the weekly reset.",
                FailureClass::ProviderQuota,
            ),
            (
                "agy",
                "Third-party quota reached for this model; please try another provider.",
                FailureClass::ProviderQuota,
            ),
            (
                "agy",
                "5-hour third-party usage limit reached; resets in 2 hours",
                FailureClass::ProviderQuota,
            ),
            (
                "claude",
                "This organization can't receive replies because of provider settings.",
                FailureClass::ProviderAccount,
            ),
            (
                "claude",
                "Your account has disabled Claude subscription access.",
                FailureClass::ProviderAccount,
            ),
            (
                "claude",
                "Login required: run claude login first",
                FailureClass::ProviderAccount,
            ),
            (
                "qwen",
                "Qwen authentication failed",
                FailureClass::ProviderAccount,
            ),
            (
                "codex",
                "Content flagged for possible wrongdoing risk by the provider.",
                FailureClass::ContentPolicy,
            ),
            (
                "claude",
                "Unexpected server error from the API",
                FailureClass::Transient,
            ),
            (
                "zori-acp",
                "agent ended its turn without a response",
                FailureClass::Incomplete,
            ),
            ("pi", "No API key for provider", FailureClass::Config),
            (
                "codex",
                "/srv/dev is not inside a Git repository",
                FailureClass::Config,
            ),
            (
                "zori",
                "patch-conflict applying 'impl': git apply failed",
                FailureClass::Workspace,
            ),
        ];
        for (harness, stderr, expected) in cases {
            let info = classify_failure(
                harness,
                Some("model"),
                Some(1),
                false,
                None,
                stderr,
                &Verdict::Retry("exit 1".into()),
            )
            .unwrap_or_else(|| panic!("{harness} failure must classify: {stderr}"));
            assert_eq!(
                info.class, *expected,
                "{harness}: {stderr} → {:?}",
                info.class
            );
            assert_eq!(info.harness, *harness);
            assert_eq!(info.model.as_deref(), Some("model"));
        }
    }

    #[test]
    fn failure_classification_covers_timeout_stream_crash_and_retry_policy() {
        let timeout = classify_failure(
            "codex",
            None,
            None,
            true,
            None,
            "partial output",
            &Verdict::Retry("timed out".into()),
        )
        .unwrap();
        assert_eq!(timeout.class, FailureClass::Timeout);
        assert!(timeout.class.allows_same_pair_retry());

        let transient = classify_failure(
            "opencode",
            None,
            Some(1),
            false,
            Some("stream disconnected before completion"),
            "",
            &Verdict::Retry("stream disconnected".into()),
        )
        .unwrap();
        assert_eq!(transient.class, FailureClass::Transient);
        assert!(transient.class.allows_same_pair_retry());

        let crash = classify_failure(
            "codex",
            None,
            Some(17),
            false,
            None,
            "unexplained harness death",
            &Verdict::Retry("exit 17".into()),
        )
        .unwrap();
        assert_eq!(crash.class, FailureClass::Crash);
        assert!(crash.class.allows_same_pair_retry());

        let stopped =
            classify_failure("codex", None, None, false, None, "", &Verdict::Stopped).unwrap();
        assert_eq!(stopped.class, FailureClass::Stopped);
        assert!(!stopped.class.allows_same_pair_retry());

        for class in [
            FailureClass::ProviderQuota,
            FailureClass::ProviderAccount,
            FailureClass::ContentPolicy,
            FailureClass::Config,
            FailureClass::Workspace,
        ] {
            assert!(
                !class.allows_same_pair_retry(),
                "{class:?} must not burn a same-pair retry"
            );
        }
    }

    #[test]
    fn failure_retry_after_parses_clock_reset_hints() {
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let info = classify_failure(
            "codex",
            None,
            Some(1),
            false,
            None,
            "Usage limit reached. Your limit will reset at 5pm",
            &Verdict::Retry("exited with code 1".into()),
        )
        .expect("quota classified");
        let at = info.retry_after.expect("clock reset parsed");
        assert!(at > before, "{at} vs {before}");
        assert_eq!(local_seconds_into_day(at), 17 * 3_600);

        let info = classify_failure(
            "codex",
            None,
            Some(1),
            false,
            None,
            "Usage limit reached. Your limit will reset at 18:00 UTC.",
            &Verdict::Retry("exited with code 1".into()),
        )
        .expect("quota classified");
        let at = info.retry_after.expect("24-hour clock reset parsed");
        assert_eq!(local_seconds_into_day(at), 18 * 3_600);
    }

    #[test]
    fn failure_retry_after_parses_relative_reset_hints() {
        let info = classify_failure(
            "agy",
            None,
            Some(1),
            false,
            None,
            "5-hour third-party usage limit reached; resets in 2 hours",
            &Verdict::Retry("exit 1".into()),
        )
        .unwrap();
        assert_eq!(info.class, FailureClass::ProviderQuota);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let retry_after = info.retry_after.expect("relative reset parsed");
        assert!(retry_after >= now + 7100, "{retry_after} vs {now}");
        assert!(retry_after <= now + 7300, "{retry_after} vs {now}");
    }

    #[test]
    fn failure_retry_after_parses_compact_reset_durations() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        // The real agy wording from the omut-crew run: `36h30m38s` used to
        // parse as nothing at all.
        for (stderr, secs) in [
            (
                "Third-party quota reached. Please switch to Gemini models or upgrade your subscription to increase your limits. Resets in 36h30m38s.",
                36 * 3600 + 30 * 60 + 38,
            ),
            ("usage limit reached; resets in 4h13m23s", 4 * 3600 + 13 * 60 + 23),
            ("slow down; try again in 45m", 45 * 60),
            ("quota; resets in 1h 30m", 90 * 60),
        ] {
            let info = classify_failure(
                "agy",
                None,
                Some(1),
                false,
                None,
                stderr,
                &Verdict::Retry("exit 1".into()),
            )
            .unwrap();
            let retry_after = info.retry_after.unwrap_or_else(|| {
                panic!("compact reset duration not parsed: {stderr}")
            });
            assert!(
                retry_after >= now + secs - 5 && retry_after <= now + secs + 5,
                "{stderr}: {retry_after} vs {now} + {secs}"
            );
        }
    }

    #[test]
    fn nudge_texts_are_not_self_triggered() {
        // A nudge must never look like the pathologies it detects — the echo
        // probe replies with the nudge text itself, and a real model might
        // quote it; either way the loop must come to rest.
        for k in [NudgeKind::Clipped, NudgeKind::Empty] {
            let t = nudge_text(k);
            assert!(!t.contains(CLIPPED_MARKER));
            assert!(ask_of(t).is_none());
            assert!(!t.trim().is_empty());
        }
        assert!(ask_of(AUTO_ANSWER).is_none());
    }
}
