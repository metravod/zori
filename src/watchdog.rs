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

/// A headless Devin that lost tool access can exit successfully with a plain
/// question and optional choices. Keep fenced examples and report prose out.
pub fn devin_access_question<'a>(reply: &'a str, stderr: &str) -> Option<&'a str> {
    if !stderr.contains("rejected a tool call that requires confirmation") {
        return None;
    }
    let mut fence = None;
    let mut candidate = None;
    for line in reply.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with("```") || line.starts_with("~~~") {
            protocol_line(line, &mut fence);
            candidate = None;
        } else if fence.is_none() {
            if line.ends_with('?') && !line.starts_with(['>', '#', '-', '*']) {
                candidate = Some(line);
            } else if !line.starts_with("- ")
                && !line.starts_with("* ")
                && !line
                    .split_once(". ")
                    .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            {
                candidate = None;
            }
        }
    }
    candidate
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
