use super::*;

/// How to drive one node: a first run (build from scratch) or a resume (steer).
#[derive(Clone)]
pub(super) enum ExecMode {
    /// Build from scratch with a snapshot of the task's upstream outputs.
    FirstRun {
        outputs: HashMap<String, String>,
        /// Operator answers/clarifications carried into an automatic fresh
        /// retry. `None` for a genuine first run or a manual rerun, where the
        /// brief is intentionally reconstructed clean.
        operator_context: Option<String>,
    },
    /// Continue a previous iteration's agent session inside a fresh workspace.
    /// Unlike `Resume`, this mode prepares a new worktree and applies dependency
    /// patches; it exists for review-feedback iterations (`continues`).
    Continue {
        source_node: String,
        session: SessionRef,
        outputs: HashMap<String, String>,
        operator_context: Option<String>,
    },
    /// Start a fresh session for the same node while deliberately retaining
    /// its existing workspace. The prior run's output/session/artifact pointers
    /// travel in `operator_context`; unlike `Continue`, dependency patches are
    /// not reapplied and worktrees are not reset. This is the truthful shape of
    /// "continue with another harness/model": a different CLI generally cannot
    /// resume the old process-local session, so zori reconstructs a handoff.
    Handoff {
        outputs: HashMap<String, String>,
        operator_context: Option<String>,
        /// Structured provenance of the pair/class this continuation is
        /// recovering from. Present on failure handoffs; a voluntary continue
        /// of a successful node may legitimately have none.
        handoff_from: Option<crate::artifacts::HandoffFrom>,
    },
    /// Resume an existing session with this human/system message (the
    /// watchdog's nudges and canned answers take the same path as a steer).
    Resume(SessionRef, String),
    /// One report-only turn after Coddy exhausted its step budget.
    CoddySummary {
        sessions_dir: PathBuf,
        session_id: String,
    },
}

/// With supervision disabled only process failures count. A non-resumable
/// agent gets a fresh attempt when a nudge would otherwise be needed.
pub(super) fn attempt_verdict(
    facts: &Attempt,
    settings: Option<&Settings>,
    can_resume: bool,
) -> Verdict {
    if facts.success && settings.is_none_or(|s| !s.ask && s.nudges == 0 && s.retry == 0) {
        return Verdict::Ok;
    }
    let verdict = crate::watchdog::judge(facts, settings.is_some_and(|s| s.ask));
    match verdict {
        Verdict::Nudge(kind) if !can_resume => {
            Verdict::Retry(format!("unfinished reply ({kind:?}), no session to resume"))
        }
        other => other,
    }
}

pub(super) fn verdict_failure(verdict: &Verdict) -> Option<String> {
    match verdict {
        Verdict::CoddyStepLimit(n) => Some(format!("Coddy reached agent.max_turns ({n} steps)")),
        Verdict::Incomplete => Some("Coddy summary reports unfinished work".into()),
        Verdict::Nudge(kind) => Some(format!("watchdog: unfinished reply ({kind:?})")),
        Verdict::Retry(reason) => Some(reason.clone()),
        _ => None,
    }
}

pub(super) fn verdict_label(verdict: &Verdict) -> &'static str {
    match verdict {
        Verdict::Ok => "accepted",
        Verdict::Ask(_) => "ask",
        Verdict::Retry(_) => "retry",
        Verdict::Nudge(_) => "nudge",
        Verdict::CoddyStepLimit(_) => "coddy-step-limit",
        Verdict::Incomplete => "incomplete",
        Verdict::Stopped => "stopped",
    }
}

/// A nonce distinguishing artifact files per attempt: a first run is `r0`,
/// its watchdog retries `r1`, `r2`, …, and every resume (steer, nudge, ask
/// answer) is the current second — so artifacts never overwrite each other.
pub(super) fn mode_nonce(mode: &ExecMode, attempt: u32) -> String {
    match mode {
        ExecMode::FirstRun { .. } | ExecMode::Continue { .. } | ExecMode::Handoff { .. } => {
            format!("r{attempt}")
        }
        ExecMode::Resume(..) | ExecMode::CoddySummary { .. } => format!("t{}", now_secs()),
    }
}

/// True when the session handle can carry a resume (the watchdog's nudges,
/// answers and parks all continue the same session; an `Opaque`/absent
/// session can only be re-run from scratch or left alone).
pub(crate) fn resumable(session: &Option<SessionRef>) -> bool {
    matches!(
        session,
        Some(
            SessionRef::Coddy { .. }
                | SessionRef::Codex { .. }
                | SessionRef::Claude { .. }
                | SessionRef::Pi { .. }
                | SessionRef::Qwen { .. }
                | SessionRef::Agy { .. }
                | SessionRef::Acp { .. }
                | SessionRef::Echo
                | SessionRef::Transcript { .. }
        )
    )
}

/// Result of one tracked child execution.
pub(crate) struct TrackedOutcome {
    /// When the child started; `None` when the spawn gate refused the attempt.
    pub started_at: Option<u64>,
    pub process: Option<artifacts::ProcessExit>,
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub timeout: Duration,
    pub success: bool,
    /// The operator's stop flag killed the child (distinguished from a
    /// timeout kill so the attempt settles `Stopped`, never `Failed`).
    pub stopped: bool,
    /// The stop came from supervisor shutdown rather than an operator click.
    /// Only meaningful when `stopped` is true.
    pub shutdown: bool,
    /// A zero-exit leader still pins its group until the protocol verdict.
    pub(super) exited_group: Option<(GroupRegistration, tokio::process::Child)>,
}

impl TrackedOutcome {
    pub(super) fn finish_group(&mut self, terminate: bool) -> std::io::Result<()> {
        if let Some((group, mut child)) = self.exited_group.take() {
            if terminate {
                group.kill_remaining();
            }
            // Unregister before reaping: after the wait the pid can be reused.
            drop(group);
            child
                .try_wait()?
                .ok_or_else(|| std::io::Error::other("expected an exited harness"))?;
        }
        Ok(())
    }
}
