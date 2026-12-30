use super::*;
use futures_util::future::BoxFuture;

/// Workspace-independent prompt construction. The core hands the factory the
/// prepared paths because several Pipeline prompts interpolate the fresh
/// worktree path; the factory itself remains owned by the DAG adapter.
pub(crate) type PromptFactory<'a> =
    Box<dyn FnOnce(PromptContext) -> BoxFuture<'a, Result<String>> + Send + 'a>;

/// Prepared workspace facts exposed to the prompt factory.
#[derive(Debug, Clone)]
pub(crate) struct PromptContext {
    pub cwd: PathBuf,
    pub work_dir: PathBuf,
    pub task_dir: PathBuf,
    pub run_dir: PathBuf,
    pub project_dir: Option<PathBuf>,
    pub has_checkout: bool,
    pub skipped_patches: Vec<String>,
}

impl PromptContext {
    pub(crate) fn prompt_ctx(&self) -> PromptCtx {
        PromptCtx {
            run_dir: Some(self.run_dir.clone()),
            task_dir: Some(self.task_dir.clone()),
            work_dir: Some(self.work_dir.clone()),
            project_dir: self.project_dir.clone(),
        }
    }
}

/// How to prepare the prompt and session for one execution-core turn.
pub(crate) enum TurnInput<'a> {
    /// A fresh session whose factory returns the complete prompt.
    Fresh {
        prompt: PromptFactory<'a>,
        reset_policy: ResetPolicy,
    },
    /// Continue an existing native or transcript-backed session. The factory
    /// returns the follow-up message; transcript sessions are reconstructed by
    /// the core from the referenced attempt artifacts.
    Resume {
        session: SessionRef,
        message: PromptFactory<'a>,
        transcript_source_node: Option<String>,
        allow_transcript_replay: bool,
        reset_policy: ResetPolicy,
        /// Pipeline `continues` resumes a session but is still a fresh execution
        /// for node-state purposes. Plain steers/nudges/answers set this false.
        fresh_execution: bool,
    },
    /// One report-only turn after Coddy exhausted its step budget.
    CoddySummary {
        sessions_dir: PathBuf,
        session_id: String,
    },
}

impl TurnInput<'_> {
    fn reset_policy(&self) -> ResetPolicy {
        match self {
            Self::Fresh { reset_policy, .. } | Self::Resume { reset_policy, .. } => *reset_policy,
            Self::CoddySummary { .. } => ResetPolicy::None,
        }
    }

    fn fresh_execution(&self) -> bool {
        match self {
            Self::Fresh { .. } => true,
            Self::Resume {
                fresh_execution, ..
            } => *fresh_execution,
            Self::CoddySummary { .. } => false,
        }
    }
}

/// Parameterizes the node lifecycle points where Pipeline discards per-attempt
/// detail and Crew must retain participant history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResetPolicy {
    /// Legacy Pipeline behavior: fresh executions clear the visible detail,
    /// output/stderr are replacement values, and spans carry no attempt slice.
    PipelineFull,
    /// Crew behavior: a fresh invocation clears only the session/execution
    /// scalars, output/stderr append into the retained detail history, and the
    /// span is tagged with nonce/invocation plus detail-slice boundaries.
    /// Constructed by the Crew scheduler stage; unit-tested here in advance.
    #[allow(dead_code)]
    CrewKeepHistory,
    /// No reset at entry and replacement output semantics. Plain Pipeline
    /// resumes use `PipelineFull` without a fresh-execution reset; this value is
    /// for callers that explicitly want no lifecycle reset.
    None,
}

impl ResetPolicy {
    fn keeps_history(self) -> bool {
        matches!(self, Self::CrewKeepHistory)
    }
}

/// Workspace preparation selected by the caller. CrewShared is part of the
/// forward interface; the Crew scheduler lands in the following stage.
pub(crate) enum WorkspaceStrategy {
    Pipeline {
        deps: Vec<(String, bool)>,
        fresh_workspace: bool,
    },
    CrewShared {
        capture_git_diff: bool,
    },
    /// Crew worktree mode: the scheduler has already prepared/synced the
    /// member checkout and supplies the exact cwd inside it.
    CrewWorktree {
        capture_git_diff: bool,
        cwd: std::path::PathBuf,
    },
}

/// Static token claims selected by the caller. Orchestration/DAG scope rules
/// stay outside the core; Crew will pass its own scope in the backend stage.
#[derive(Debug, Clone, Default)]
pub(crate) struct TokenGrant {
    pub scopes: Vec<crate::control::AgentScope>,
    pub depth: u32,
    #[allow(dead_code)]
    pub invocation_id: Option<String>,
}

/// Input of one execution-core turn.
pub(crate) struct TurnRequest<'a> {
    pub task: &'a Task,
    pub conn: &'a Connector,
    pub input: TurnInput<'a>,
    pub nonce_hint: &'a str,
    pub workspace: WorkspaceStrategy,
    pub token_grant: TokenGrant,
    pub extra_env: Vec<(String, String)>,
    pub permission_mode: Option<crate::config::PermissionMode>,
    pub supervision: Option<&'a Settings>,
    pub supervise_failures: bool,
    pub stop: &'a StopSet,
    pub invocation_id: Option<String>,
    pub write_output_md: bool,
    /// Provenance attached to fresh handoff attempts in meta/manifest.
    pub handoff_from: Option<crate::artifacts::HandoffFrom>,
}

/// Structured result of one execution-core turn. The Pipeline adapter consumes
/// only verdict/status/captured; the remaining fields are the Crew scheduler's
/// interface (next stage) and are unit-tested here in advance.
#[allow(dead_code)]
pub(crate) struct TurnOutcome {
    pub nonce: String,
    pub attempt_dir: PathBuf,
    pub verdict: Verdict,
    pub status: TaskStatus,
    pub reply: String,
    pub stderr: String,
    pub session: Option<SessionRef>,
    pub session_recreated: bool,
    pub usage: connectors::CliUsage,
    pub captured: Option<paths::Captured>,
    #[allow(dead_code)]
    pub crew_diff: Option<PathBuf>,
    #[allow(dead_code)]
    pub crew_upstream: Option<crate::crew::diff::CrewUpstreamCapture>,
    /// Structured provider/config/workspace diagnosis for a failed turn.
    pub failure_info: Option<crate::watchdog::FailureInfo>,
    pub started_at: Option<u64>,
    pub ended_at: u64,
}

impl TurnOutcome {
    fn stopped_without_execution() -> Self {
        Self {
            nonce: String::new(),
            attempt_dir: PathBuf::new(),
            verdict: Verdict::Stopped,
            status: TaskStatus::Stopped,
            reply: String::new(),
            stderr: String::new(),
            session: None,
            session_recreated: false,
            usage: connectors::CliUsage::default(),
            captured: None,
            crew_diff: None,
            crew_upstream: None,
            failure_info: None,
            started_at: None,
            ended_at: now_secs(),
        }
    }
}

/// Manifest reason for an attempt stopped before a child could start.
pub(super) fn stopped_before_execution(shutdown: bool) -> String {
    if shutdown {
        "interrupted by zori shutdown before the attempt started".to_string()
    } else {
        "stopped: stopped by operator before the attempt started".to_string()
    }
}

/// Record a terminal node state that never reached workspace preparation or
/// process spawn. Skips use the same manifest shape as pre-spawn stops.
pub(super) fn record_no_execution(
    art: &RunArtifacts,
    emitter: &Emitter,
    task: &Task,
    status: TaskStatus,
    reason: &str,
) {
    art.manifest.record_attempt(
        &task.id,
        &task.harness,
        task.model.clone(),
        task.optional,
        &task.depends_on,
        status.label(),
        AttemptRecord {
            status: status.label().to_string(),
            error: Some(reason.into()),
            exit_code: None,
            started_at: None,
            ended_at: Some(now_secs()),
            cwd: None,
            session: None,
            out: None,
            details: artifacts::AttemptDetails {
                queued_at: emitter.persistence_snapshot().nodes[&task.id].queued_at,
                ..Default::default()
            },
        },
    );
}

pub(super) fn workspace_error_verdict(error: &anyhow::Error) -> &'static str {
    if error.is::<paths::PatchConflict>() {
        "patch-conflict"
    } else {
        "driver-error"
    }
}

fn handoff_system_note(task: &Task, handoff: &crate::artifacts::HandoffFrom) -> String {
    let previous = match &handoff.model {
        Some(model) => format!("{}·{}", handoff.harness, model),
        None => handoff.harness.clone(),
    };
    let current = match &task.model {
        Some(model) => format!("{}·{}", task.harness, model),
        None => task.harness.clone(),
    };
    format!(
        "[zori] {} on {previous} → handing off to {current}; workspace and artifacts were preserved",
        handoff.class.as_str()
    )
}

fn reset_node_for_policy(emitter: &Emitter, id: &str, transcript_reset: bool, policy: ResetPolicy) {
    match policy {
        ResetPolicy::PipelineFull => {
            let _ = emitter.mutate_node_detail(id, |n| {
                n.session = None;
                n.compare = None;
                n.derby = None;
                n.clear_details(transcript_reset);
                n.exit_code = None;
                n.progress = Default::default();
            });
        }
        ResetPolicy::CrewKeepHistory => {
            let _ = emitter.mutate_node_detail(id, |n| {
                n.session = None;
                n.exit_code = None;
                n.progress = Default::default();
            });
        }
        ResetPolicy::None => {}
    }
}

fn history_detail_text(current: &str, next: String) -> String {
    if next.is_empty() {
        current.to_string()
    } else if current.is_empty() || next.starts_with(current) {
        next
    } else {
        format!("{current}\n\n{next}")
    }
}

fn replace_output_for_policy(
    node: &mut crate::state::DetailOps<'_>,
    policy: ResetPolicy,
    next: String,
) {
    let next = if policy.keeps_history() {
        history_detail_text(&node.output, next)
    } else {
        next
    };
    node.replace_output(next);
}

fn replace_stderr_for_policy(
    node: &mut crate::state::DetailOps<'_>,
    policy: ResetPolicy,
    next: String,
) {
    let next = if policy.keeps_history() {
        history_detail_text(&node.stderr, next)
    } else {
        next
    };
    node.replace_stderr(next);
}

fn attempt_start_for(
    policy: ResetPolicy,
    nonce: &str,
    invocation_id: Option<&str>,
) -> AttemptStart {
    if policy.keeps_history() {
        AttemptStart {
            nonce: Some(nonce.to_string()),
            invocation_id: invocation_id.map(str::to_owned),
        }
    } else {
        AttemptStart::default()
    }
}

fn commit_attempt(
    node: &mut crate::state::TaskNode,
    status: TaskStatus,
    verdict: &Verdict,
    ended_at: u64,
    policy: ResetPolicy,
) {
    node.metrics_mut().verdict = Some(verdict_label(verdict).into());
    let attempt = node.attempts.last_mut().expect("started attempt");
    attempt.ended_at = Some(ended_at);
    attempt.status = Some(status.label().to_string());
    attempt.verdict = Some(verdict_label(verdict).into());
    if policy.keeps_history() {
        attempt.turn_end = Some(node.turns.len());
        attempt.thought_end = Some(node.thoughts.len());
        attempt.tool_end = Some(node.tool_calls.len());
    }
    if status == TaskStatus::Waiting {
        node.ask = node
            .questions
            .iter()
            .find(|q| !q.closed && q.answer.is_none())
            .map(|q| format!("ASK: {}", q.text));
        if node.ask.is_some() {
            node.status = TaskStatus::Waiting;
        } else {
            attempt.waiting_ended_at = Some(ended_at);
        }
    } else {
        node.ask = None;
        for q in &mut node.questions {
            q.closed = true;
        }
    }
}

fn unattended_asks(supervision: Option<&Settings>, verdict: &Verdict, reply: &str) -> u32 {
    if !supervision.is_some_and(|settings| settings.ask && settings.unattended) {
        return 0;
    }
    let mut fence = None;
    let count = reply
        .lines()
        .filter_map(|line| crate::watchdog::protocol_line(line, &mut fence))
        .filter_map(crate::watchdog::question_line)
        .count();
    u32::try_from(count)
        .unwrap_or(u32::MAX)
        .max(u32::from(matches!(verdict, Verdict::Ask(_))))
}

fn attempt_status(verdict: &Verdict, failed: bool, settings: Option<&Settings>) -> TaskStatus {
    match verdict {
        Verdict::Stopped => TaskStatus::Stopped,
        Verdict::Ask(_) if settings.is_some_and(|s| !s.unattended) => TaskStatus::Waiting,
        _ if failed => TaskStatus::Failed,
        _ => TaskStatus::Done,
    }
}

/// Harness output parsed without access to the run driver or emitter.
pub(crate) struct ParsedHarnessOutput {
    pub agent_reply: String,
    pub final_reply: Option<String>,
    pub resolved_session: Option<SessionRef>,
    pub stream_error: Option<String>,
    pub usage: connectors::CliUsage,
    pub accepted_warning: Option<String>,
}

/// Parse the captured stdout of the built-in JSONL harnesses into the text
/// sent downstream, the final reply used for watchdog judgement, usage, and a
/// resumable session handle. This is deliberately independent of `TrackedRun`
/// and `Emitter` so both Pipeline and future Crew turns share exactly one
/// implementation.
pub(crate) fn parse_harness_output(
    conn_id: &str,
    out: &TrackedOutcome,
    harness_session: Option<SessionRef>,
    opencode_watchdog: bool,
) -> ParsedHarnessOutput {
    let mut usage = connectors::CliUsage::default();
    let mut accepted_warning = None;
    let (agent_reply, final_reply, resolved_session, stream_error) = match conn_id {
        "codex" => {
            let mut ev = connectors::parse_codex_jsonl(&out.stdout);
            usage = std::mem::take(&mut ev.usage);
            let error = ev.error.or_else(|| {
                (!ev.turn_completed && !ev.agent_messages.is_empty())
                    .then(|| "Codex stream ended before turn.completed".to_owned())
            });
            let sess = ev
                .thread_id
                .map(|thread_id| SessionRef::Codex { thread_id });
            (
                ev.agent_messages.join("\n\n"),
                ev.agent_messages.pop(),
                sess.or(harness_session),
                error,
            )
        }
        "opencode" => {
            let mut ev = connectors::parse_opencode_jsonl(&out.stdout);
            usage = std::mem::take(&mut ev.usage);
            let final_reply = ev.agent_texts[ev.final_step_start..].join("\n\n");
            let facts = Attempt {
                reply: &final_reply,
                success: out.success,
                timed_out: out.timed_out,
                exit_code: out.exit_code,
            };
            let accept = opencode_watchdog && crate::watchdog::accept_opencode_report(&facts, &ev);
            let sess = ev.session_id.map(|session_id| SessionRef::Acp {
                harness: "opencode".into(),
                id: session_id,
            });
            if accept {
                accepted_warning = ev.late_input_error;
                (
                    final_reply.clone(),
                    Some(final_reply),
                    sess.or(harness_session),
                    None,
                )
            } else {
                let error = ev.error.or(ev.late_input_error).or_else(|| {
                    ev.step_open
                        .then(|| "OpenCode stream ended before step_finish".to_owned())
                });
                (
                    ev.agent_texts.join("\n\n"),
                    Some(final_reply),
                    sess.or(harness_session),
                    error,
                )
            }
        }
        "claude" => {
            let mut ev = connectors::parse_claude_jsonl(&out.stdout);
            usage = std::mem::take(&mut ev.usage);
            let error = ev.error.or_else(|| {
                ((out.success || !ev.agent_texts.is_empty()) && ev.result.is_none())
                    .then(|| "Claude Code stream ended before result".to_owned())
            });
            let session = ev
                .session_id
                .map(|session_id| SessionRef::Claude { session_id });
            let reply = ev
                .result
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| ev.agent_texts.join("\n\n"));
            (reply, None, session.or(harness_session), error)
        }
        "pi" => {
            let mut ev = connectors::parse_pi_jsonl(&out.stdout);
            usage = std::mem::take(&mut ev.usage);
            let error = ev.error.or_else(|| {
                if !out.success {
                    return None; // Preserve pi startup errors and the exit status.
                }
                if !ev.completed {
                    return Some("pi stream ended before agent_settled".to_owned());
                }
                let expected = match &harness_session {
                    Some(SessionRef::Pi { session_id, .. }) => Some(session_id.as_str()),
                    _ => None,
                };
                if ev.session_id.is_none() || ev.session_id.as_deref() != expected {
                    return Some("pi stream did not confirm the requested session id".to_owned());
                }
                ev.final_text
                    .is_none()
                    .then(|| "pi stream has no final assistant message".to_owned())
            });
            let reply = if error.is_some() || !out.success {
                ev.agent_texts.join("\n\n")
            } else {
                ev.final_text.clone().unwrap_or_default()
            };
            (reply, ev.final_text, harness_session, error)
        }
        "qwen" => {
            let mut ev = connectors::parse_qwen_jsonl(&out.stdout);
            usage = std::mem::take(&mut ev.usage);
            let error = ev.error.or_else(|| {
                (!ev.result_received && out.success)
                    .then(|| "Qwen Code stream ended before its result".to_owned())
            });
            let sess = ev
                .session_id
                .map(|session_id| SessionRef::Qwen { session_id });
            if ev.agent_texts.is_empty() {
                ev.agent_texts.extend(ev.result_text);
            }
            let final_reply = ev.agent_texts[ev.final_message_start..].join("\n\n");
            (
                ev.agent_texts.join("\n\n"),
                Some(final_reply),
                sess.or(harness_session),
                error,
            )
        }
        "agy" => {
            let mut ev = connectors::parse_agy_jsonl(&out.stdout);
            usage = std::mem::take(&mut ev.usage);
            let error = ev.error.or_else(|| {
                ((out.success || !ev.agent_texts.is_empty()) && !ev.result_received)
                    .then(|| "Antigravity stream ended before result".to_owned())
            });
            let sess = ev
                .session_id
                .map(|conversation_id| SessionRef::Agy { conversation_id });
            let reply = ev
                .result
                .filter(|text| !text.trim().is_empty())
                .unwrap_or_else(|| ev.agent_texts.join("\n\n"));
            (reply, None, sess.or(harness_session), error)
        }
        _ => (out.stdout.clone(), None, harness_session, None),
    };
    ParsedHarnessOutput {
        agent_reply,
        final_reply,
        resolved_session,
        stream_error,
        usage,
        accepted_warning,
    }
}

pub(crate) struct PlannedTurn {
    pub spawn: connectors::SpawnPlan,
    pub harness_session: Option<SessionRef>,
    pub prompt: String,
}

pub(crate) enum ResolvedTurn {
    Fresh {
        prompt: String,
    },
    Resume {
        session: SessionRef,
        message: String,
        transcript_source_node: Option<String>,
        allow_transcript_replay: bool,
    },
    CoddySummary {
        sessions_dir: PathBuf,
        session_id: String,
    },
}

/// Build the spawn plan for one already-rendered turn. Besides argv planning
/// this owns the harness session minting rules (coddy/pi/transcript) and the
/// transcript replay reconstruction, so the DAG adapter only supplies the
/// semantic message.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn plan_turn_command(
    conn: &Connector,
    task: &Task,
    turn: ResolvedTurn,
    flag_cwd: Option<&Path>,
    cwd: &Path,
    effective_mode: Option<crate::config::PermissionMode>,
    sessions_dir: &Path,
    run_id: &str,
    dirs: &RunDirs,
    nonce: &str,
    supervision: Option<&Settings>,
) -> Result<PlannedTurn> {
    match turn {
        ResolvedTurn::Fresh { prompt } => {
            let mut sp = connectors::plan_with_mode(conn, task, &prompt, flag_cwd, effective_mode)?;
            // Coddy: mint a fixed session id and isolate it so a sibling task in
            // the same cwd can never be the "most recent". Review M5: merged at
            // the `--` terminator, not appended — a dash-first prompt makes
            // `plan()` close options early, and a blind extend would bury these
            // very flags among positional text.
            let session = if conn.id == "coddy" {
                let sid = new_coddy_session_id(run_id, &task.id);
                connectors::insert_track_args(
                    &mut sp.argv,
                    connectors::track_args(conn, &sid, sessions_dir),
                );
                Some(SessionRef::Coddy {
                    sessions_dir: sessions_dir.to_path_buf(),
                    session_id: sid,
                })
            } else if conn.id == "pi" {
                // pi embeds the id in its filename alongside a timestamp. The
                // run already has its own directory, so a per-attempt nonce
                // suffices even for long flow and node names.
                let sid = format!("pi_{}", artifacts::next_millis());
                connectors::insert_track_args(
                    &mut sp.argv,
                    connectors::track_args(conn, &sid, sessions_dir),
                );
                Some(SessionRef::Pi {
                    sessions_dir: sessions_dir.to_path_buf(),
                    session_id: sid,
                })
            } else if conn.transcript_chat {
                Some(SessionRef::Transcript {
                    attempt: nonce.to_string(),
                })
            } else {
                // Request the stream format for the reply and session key.
                connectors::insert_track_args(
                    &mut sp.argv,
                    connectors::track_args(conn, "", sessions_dir),
                );
                None
            };
            Ok(PlannedTurn {
                spawn: sp,
                harness_session: session,
                prompt,
            })
        }
        ResolvedTurn::Resume {
            session,
            message,
            transcript_source_node,
            allow_transcript_replay,
        } => {
            if let SessionRef::Transcript { attempt } = &session {
                anyhow::ensure!(
                    allow_transcript_replay,
                    "transcript replay disabled for {}",
                    conn.id
                );
                anyhow::ensure!(
                    conn.transcript_chat,
                    "transcript chat disabled for {}",
                    conn.id
                );
                anyhow::ensure!(
                    Path::new(attempt).file_name() == Some(attempt.as_ref()),
                    "invalid attempt id"
                );
                // Transcript-backed harnesses have no server-side session. A
                // pipeline continuation reads the SOURCE node's previous attempt;
                // an ordinary resume reads this task's own previous attempt.
                let source = transcript_source_node.as_deref().unwrap_or(&task.id);
                let previous = dirs.attempt_dir(source, attempt);
                let iteration = transcript_source_node.is_some();
                let prior_prompt = tokio::fs::read_to_string(previous.join("prompt.txt"))
                    .await
                    .context(if iteration {
                        "reading the previous iteration conversation prompt"
                    } else {
                        "reading the previous conversation prompt"
                    })?;
                let reply = tokio::fs::read_to_string(previous.join("out.txt"))
                    .await
                    .context(if iteration {
                        "reading the previous iteration agent reply"
                    } else {
                        "reading the previous agent reply"
                    })?;
                let protocol = if prior_prompt.contains("# Operator communication protocol") {
                    None
                } else {
                    supervision.and_then(crate::watchdog::preamble)
                };
                let prompt = format!("{prior_prompt}\n{}\n# Previous assistant reply\n{reply}\n\n# Follow-up message\n{message}\n\nContinue the task from this exchange and the work already in this directory.", protocol.as_deref().unwrap_or(""));
                let mut continued = conn.clone();
                if continued.prompt_file_flag.is_some() && continued.prompt_via == PromptVia::Arg {
                    continued.prompt_via = PromptVia::File;
                }
                let sp = connectors::plan_with_mode(
                    &continued,
                    task,
                    &prompt,
                    flag_cwd,
                    effective_mode,
                )?;
                Ok(PlannedTurn {
                    spawn: sp,
                    harness_session: Some(SessionRef::Transcript {
                        attempt: nonce.to_string(),
                    }),
                    prompt,
                })
            } else {
                let sp = connectors::resume_plan_with_options(
                    conn,
                    &session,
                    &message,
                    Some(cwd),
                    &task.args,
                    task.model.as_deref(),
                    effective_mode,
                )?;
                // Keep the original session handle: subsequent steers and
                // watchdog turns belong to the same continued conversation.
                Ok(PlannedTurn {
                    spawn: sp,
                    harness_session: Some(session),
                    prompt: message,
                })
            }
        }
        ResolvedTurn::CoddySummary {
            sessions_dir: summary_sessions_dir,
            session_id,
        } => {
            let prompt = crate::watchdog::CODDY_SUMMARY;
            let mut sp = connectors::plan_with_mode(conn, task, prompt, flag_cwd, effective_mode)?;
            connectors::insert_track_args(
                &mut sp.argv,
                connectors::track_args(conn, &session_id, &summary_sessions_dir),
            );
            let session = SessionRef::Coddy {
                sessions_dir: summary_sessions_dir,
                session_id,
            };
            Ok(PlannedTurn {
                spawn: sp,
                harness_session: Some(session),
                prompt: prompt.to_owned(),
            })
        }
    }
}

/// Shared process/artifact execution engine. It owns no DAG topology, prompt
/// interpolation, dependency collection, or orchestration policy: those arrive
/// in [`TurnRequest`] and the prompt factory. Pipeline and (next stage) Crew
/// therefore share the same process lifecycle, capture, verdict, artifact, and
/// node-span bookkeeping.
pub(crate) struct ExecutionCore<'a> {
    pub emitter: &'a Emitter,
    pub art: &'a RunArtifacts,
    pub flow_cwd: Option<PathBuf>,
    pub sessions_dir: &'a Path,
    pub permits: &'a Semaphore,
    pub answers: &'a Arc<tokio::sync::Notify>,
    pub control: Option<&'a crate::control::RunControl>,
    pub default_timeout: u64,
    #[cfg(test)]
    pub pre_spawn_probe: Option<super::run::PreSpawnProbe>,
}

impl<'a> ExecutionCore<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        emitter: &'a Emitter,
        art: &'a RunArtifacts,
        flow_cwd: Option<PathBuf>,
        sessions_dir: &'a Path,
        permits: &'a Semaphore,
        answers: &'a Arc<tokio::sync::Notify>,
        control: Option<&'a crate::control::RunControl>,
        default_timeout: u64,
        #[cfg(test)] pre_spawn_probe: Option<super::run::PreSpawnProbe>,
    ) -> Self {
        Self {
            emitter,
            art,
            flow_cwd,
            sessions_dir,
            permits,
            answers,
            control,
            default_timeout,
            #[cfg(test)]
            pre_spawn_probe,
        }
    }

    /// Execute one turn, writing status/transcript/output/artifacts and
    /// returning the recorded verdict. An `Err` is a driver-level failure
    /// (bad argv, unresolvable prompt, workspace preparation failure).
    pub(crate) async fn execute_turn(&self, request: TurnRequest<'a>) -> Result<TurnOutcome> {
        let TurnRequest {
            task,
            conn,
            input,
            nonce_hint,
            workspace,
            token_grant,
            extra_env,
            permission_mode,
            supervision,
            supervise_failures,
            stop,
            invocation_id,
            write_output_md,
            handoff_from,
        } = request;
        let reset_policy = input.reset_policy();
        let fresh_execution = input.fresh_execution();
        let emitter = self.emitter;

        let permit = tokio::select! {
            biased;
            _ = stop.fired() => None,
            permit = self.permits.acquire() => Some(permit.expect("semaphore closed")),
        };
        let Some(permit) = permit.filter(|_| !stop.is_fired()) else {
            let reason = stopped_before_execution(stop.is_shutdown());
            record_no_execution(self.art, emitter, task, TaskStatus::Stopped, &reason);
            return Ok(TurnOutcome::stopped_without_execution());
        };
        let timeout = timeout_for(task, self.default_timeout);
        let queued_at = emitter.persistence_snapshot().nodes[&task.id].queued_at;

        // The task's subtree + isolated work dir + attempt dir (r0/r1/… for
        // fresh attempts, t<secs> per steer/watchdog resume — the old flat
        // nonce-suffixed names, now one directory per attempt).
        let task_dir = self.art.dirs.ensure_task(&task.id)?;
        let journal = self.art.manifest.snapshot();
        let (attempt_dir, attempt_nonce) =
            self.art.dirs.claim_attempt(&task.id, nonce_hint, |nonce| {
                journal
                    .tasks
                    .get(&task.id)
                    .is_some_and(|entry| entry.attempts.contains_key(nonce))
            })?;
        let is_retry = nonce_hint.starts_with('r') && nonce_hint != "r0";
        let nonce = attempt_nonce;
        if let Some(inv_id) = invocation_id.as_deref() {
            emitter.mutate_control(|st| {
                if let Some(crew) = st.crew.as_mut() {
                    if let Some(inv) = crew.invocation_mut(inv_id) {
                        inv.attempt_nonce = Some(nonce.clone());
                    }
                }
            });
        }
        let fresh_workspace = matches!(
            &workspace,
            WorkspaceStrategy::Pipeline {
                fresh_workspace: true,
                ..
            }
        );
        let (capture_crew_diff, workspace_res) = match workspace {
            WorkspaceStrategy::Pipeline {
                deps,
                fresh_workspace,
            } => (
                false,
                self.art
                    .prepare_workspace(
                        self.flow_cwd.clone(),
                        task.clone(),
                        deps,
                        fresh_workspace,
                        attempt_dir.clone(),
                    )
                    .await
                    .map(|ws| (ws, fresh_workspace)),
            ),
            WorkspaceStrategy::CrewShared { capture_git_diff } => {
                let work_dir = self.art.dirs.work_dir(&task.id);
                let res = (|| -> Result<paths::AttemptWorkspace> {
                    std::fs::create_dir_all(&work_dir).with_context(|| {
                        format!("creating crew task work dir {}", work_dir.display())
                    })?;
                    let cwd = if task.workspace == Some(Workspace::Task) {
                        artifacts::absolute(&work_dir)
                    } else {
                        task.cwd
                            .as_deref()
                            .or(self.flow_cwd.as_deref())
                            .map(artifacts::absolute)
                            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
                    };
                    let execution_env = self.art.dirs.prepare_execution_env(&task.id, &nonce)?;
                    Ok(paths::AttemptWorkspace {
                        flag: Some(cwd.clone()),
                        cwd,
                        work: work_dir,
                        checkout: None,
                        fallback: None,
                        skipped_patches: Vec::new(),
                        execution_env,
                    })
                })();
                (capture_git_diff, res.map(|ws| (ws, false)))
            }
            WorkspaceStrategy::CrewWorktree {
                capture_git_diff,
                cwd: member_cwd,
            } => {
                let work_dir = self.art.dirs.work_dir(&task.id);
                let res = (|| -> Result<paths::AttemptWorkspace> {
                    std::fs::create_dir_all(&work_dir).with_context(|| {
                        format!("creating crew task work dir {}", work_dir.display())
                    })?;
                    std::fs::create_dir_all(&member_cwd).with_context(|| {
                        format!("creating crew member cwd {}", member_cwd.display())
                    })?;
                    let cwd = artifacts::absolute(&member_cwd);
                    let execution_env = self.art.dirs.prepare_execution_env(&task.id, &nonce)?;
                    Ok(paths::AttemptWorkspace {
                        flag: Some(cwd.clone()),
                        cwd,
                        work: work_dir,
                        checkout: None,
                        fallback: None,
                        skipped_patches: Vec::new(),
                        execution_env,
                    })
                })();
                (capture_git_diff, res.map(|ws| (ws, false)))
            }
        };
        let (
            paths::AttemptWorkspace {
                cwd,
                flag: flag_cwd,
                work: work_dir,
                checkout,
                fallback,
                skipped_patches,
                execution_env,
            },
            _fresh_workspace,
        ) = match workspace_res {
            Ok(pair) => pair,
            Err(error) => {
                let failure_info = crate::watchdog::classify_driver_failure(
                    &task.harness,
                    task.model.as_deref(),
                    &error,
                );
                if fresh_workspace {
                    emitter.mutate_control(|st| {
                        st.nodes
                            .get_mut(&task.id)
                            .expect("claimed node")
                            .metrics_mut()
                            .workspace_fallback = None;
                    });
                }
                tokio::fs::write(attempt_dir.join("err.txt"), format!("{error:#}")).await?;
                let meta = AttemptMeta {
                    harness: task.harness.clone(),
                    model: task.model.clone(),
                    argv: Vec::new(),
                    env_keys: Vec::new(),
                    status: "failed".into(),
                    exit_code: None,
                    started_at: None,
                    ended_at: Some(now_secs()),
                    cwd: None,
                    prompt_sha256: artifacts::sha256_hex(b""),
                    invocation_id: invocation_id.clone(),
                    details: artifacts::AttemptDetails {
                        queued_at,
                        verdict: Some(workspace_error_verdict(&error).into()),
                        process: None,
                        failure: Some(failure_info),
                        ..Default::default()
                    },
                    runtime: Some(artifacts::AttemptRuntime::current()),
                };
                if let Err(e) = artifacts::write_meta(&attempt_dir, &meta) {
                    eprintln!(
                        "warning: writing preparation failure metadata at {}: {e:#}",
                        attempt_dir.display()
                    );
                }
                self.art.manifest.record_attempt(
                    &task.id,
                    &task.harness,
                    task.model.clone(),
                    task.optional,
                    &task.depends_on,
                    &nonce,
                    AttemptRecord {
                        status: "failed".into(),
                        error: Some(format!("{error:#}")),
                        exit_code: None,
                        started_at: None,
                        ended_at: Some(now_secs()),
                        cwd: None,
                        session: None,
                        out: None,
                        details: meta.details.clone(),
                    },
                );
                return Err(error);
            }
        };
        emitter.mutate_control(|st| {
            let node = st.nodes.get_mut(&task.id).expect("claimed node");
            node.metrics_mut().workspace_fallback = fallback.clone();
        });
        if let Some(reason) = &fallback {
            emitter.emit(RunEvent::Notice(
                &task.id,
                &format!("Git worktree unavailable, using scratch: {reason}"),
            ));
        }
        let prompt_context = PromptContext {
            cwd: cwd.clone(),
            work_dir: work_dir.clone(),
            task_dir: task_dir.clone(),
            run_dir: self.art.dirs.root().to_path_buf(),
            project_dir: self.art.project_dir.clone(),
            has_checkout: checkout.is_some(),
            skipped_patches,
        };
        let transcript_reset = matches!(task.view.as_deref(), Some("compare") | Some("derby"));
        let attempt_start = attempt_start_for(reset_policy, &nonce, invocation_id.as_deref());

        // The scripted harnesses — `echo` (test probe) and `prompt` (the
        // starting block) — run no process; `prompt` shares the path because
        // its output is likewise just the rendered prompt. Neither gets the
        // ask-protocol preamble: echo's reply is the prompt verbatim (and tests
        // assert byte-exact outputs), the prompt block is data.
        if conn.id == "echo" || conn.id == "prompt" {
            let started_at = now_secs();
            if fresh_execution {
                reset_node_for_policy(emitter, &task.id, transcript_reset, reset_policy);
                if let Some(handoff) = &handoff_from {
                    emitter.append_turn(&task.id, Role::System, handoff_system_note(task, handoff));
                }
            }
            if attempt_start.nonce.is_some() || attempt_start.invocation_id.is_some() {
                emitter.start_execution_attempt(&task.id, started_at, &attempt_start);
            } else {
                emitter.start_execution(&task.id, started_at);
            }
            let resolved = resolve_turn_input(input, prompt_context).await?;
            let reply = match resolved {
                ResolvedTurn::Fresh { prompt } => prompt,
                ResolvedTurn::Resume { message, .. } => message,
                ResolvedTurn::CoddySummary { .. } => {
                    unreachable!("summary belongs to a Coddy task")
                }
            };
            emitter.end_execution(&task.id, now_secs());
            drop(permit);
            if supervision.is_some_and(|s| s.ask && !s.unattended) {
                publish_questions(emitter, &task.id, &reply, &mut None);
            }
            let verdict = attempt_verdict(
                &Attempt {
                    reply: &reply,
                    success: true,
                    timed_out: false,
                    exit_code: Some(0),
                },
                supervision.filter(|_| supervise_failures),
                true,
            );
            let verdict = question_verdict(
                emitter,
                &task.id,
                verdict,
                true,
                supervision.is_some_and(|s| s.unattended),
            );
            let error = verdict_failure(&verdict);
            let status = attempt_status(&verdict, error.is_some(), supervision);
            let _ = tokio::fs::write(attempt_dir.join("prompt.txt"), &reply).await;
            let _ = tokio::fs::write(attempt_dir.join("out.txt"), &reply).await;
            if write_output_md {
                let _ = tokio::fs::write(attempt_dir.join("output.md"), &reply).await;
            }
            let stderr =
                paths::workspace_stderr(error.clone().unwrap_or_default(), fallback.as_deref());
            let _ = tokio::fs::write(attempt_dir.join("err.txt"), &stderr).await;
            let captured = paths::capture(checkout, &attempt_dir).await;
            let unattended_asks = unattended_asks(supervision, &verdict, &reply);
            let ended_at = now_secs();
            let session = Some(SessionRef::Echo);
            let failure_info = error.as_ref().and_then(|_| {
                crate::watchdog::classify_failure(
                    &conn.id,
                    task.model.as_deref(),
                    None,
                    false,
                    None,
                    &stderr,
                    &verdict,
                )
            });
            if let Some(failure) = &failure_info {
                crate::limits::note_failure(&task.harness, task.model.as_deref(), failure);
            }
            self.persist_attempt(
                task,
                &nonce,
                &attempt_dir,
                AttemptMeta {
                    harness: conn.id.clone(),
                    model: task.model.clone(),
                    argv: vec![],
                    env_keys: env_keys(conn, task),
                    status: status.label().to_string(),
                    exit_code: None,
                    started_at: Some(started_at),
                    ended_at: Some(ended_at),
                    cwd: Some(cwd.clone()),
                    prompt_sha256: artifacts::sha256_hex(reply.as_bytes()),
                    invocation_id: invocation_id.clone(),
                    details: artifacts::AttemptDetails {
                        queued_at,
                        verdict: Some(verdict_label(&verdict).into()),
                        process: None,
                        failure: failure_info.clone(),
                        handoff_from: handoff_from.clone(),
                        ..Default::default()
                    },
                    runtime: Some(artifacts::AttemptRuntime::current()),
                },
                error.clone(),
                Some(&reply),
                session.clone(),
            );
            let _ = emitter.mutate_node_detail(&task.id, |n| {
                n.session = session.clone();
                n.push_turn(Role::Agent, reply.clone());
                replace_output_for_policy(n, reset_policy, reply.clone());
                replace_stderr_for_policy(n, reset_policy, stderr.clone());
                let metrics = n.metrics_mut();
                metrics.retries += u32::from(is_retry);
                metrics.asks = metrics.asks.saturating_add(unattended_asks);
                if let Some(failure) = &failure_info {
                    metrics.last_failure = Some(failure.clone());
                }
                commit_attempt(n, status, &verdict, ended_at, reset_policy);
            });
            return Ok(TurnOutcome {
                nonce,
                attempt_dir,
                verdict,
                status,
                reply,
                stderr,
                session,
                session_recreated: false,
                usage: connectors::CliUsage::default(),
                captured: captured?,
                crew_diff: None,
                crew_upstream: None,
                failure_info,
                started_at: Some(started_at),
                ended_at,
            });
        }

        let resolved = resolve_turn_input(input, prompt_context).await?;
        let summarizing = matches!(resolved, ResolvedTurn::CoddySummary { .. });
        let effective_mode = permission_mode;
        let run_id = emitter.persistence_snapshot().run_id.clone();
        let planned = plan_turn_command(
            conn,
            task,
            resolved,
            flag_cwd.as_deref(),
            &cwd,
            effective_mode,
            self.sessions_dir,
            &run_id,
            &self.art.dirs,
            &nonce,
            supervision,
        )
        .await?;
        let PlannedTurn {
            spawn: mut sp,
            harness_session,
            prompt,
        } = planned;

        // The attempt's prompt: the rendered prompt on a first run, the human
        // message on a steer. Kept forever (provenance); File-mode harnesses
        // get its path substituted into argv, replacing the deleted temp file.
        tokio::fs::write(attempt_dir.join("prompt.txt"), &prompt)
            .await
            .with_context(|| "writing prompt file")?;
        if sp.file_prompt.is_some() {
            // The runs root is often relative (`zori-runs`) and the child
            // resolves argv paths against ITS cwd (the task work dir), so the
            // prompt-file path must be absolute — a relative one exits the CLI
            // before it ever reads the prompt.
            let prompt_path = artifacts::absolute(&attempt_dir.join("prompt.txt"));
            for tok in sp.argv.iter_mut() {
                if tok == "__ZORI_PROMPT_FILE__" {
                    *tok = prompt_path.display().to_string();
                }
            }
        }

        if stop.is_fired() {
            let reason = stopped_before_execution(stop.is_shutdown());
            let _ = tokio::fs::write(attempt_dir.join("err.txt"), &reason).await;
            self.persist_attempt(
                task,
                &nonce,
                &attempt_dir,
                AttemptMeta {
                    harness: conn.id.clone(),
                    model: task.model.clone(),
                    argv: sp.argv,
                    env_keys: env_keys(conn, task),
                    status: "stopped".into(),
                    exit_code: None,
                    started_at: None,
                    ended_at: Some(now_secs()),
                    cwd: Some(cwd),
                    prompt_sha256: artifacts::sha256_hex(prompt.as_bytes()),
                    invocation_id: invocation_id.clone(),
                    details: artifacts::AttemptDetails {
                        queued_at,
                        verdict: Some("stopped".into()),
                        process: None,
                        ..Default::default()
                    },
                    runtime: Some(artifacts::AttemptRuntime::current()),
                },
                Some(reason),
                None,
                None,
            );
            return Ok(TurnOutcome {
                nonce,
                attempt_dir,
                verdict: Verdict::Stopped,
                status: TaskStatus::Stopped,
                reply: String::new(),
                stderr: String::new(),
                session: None,
                session_recreated: false,
                usage: connectors::CliUsage::default(),
                captured: None,
                crew_diff: None,
                crew_upstream: None,
                failure_info: None,
                started_at: None,
                ended_at: now_secs(),
            });
        }
        if fresh_execution {
            reset_node_for_policy(emitter, &task.id, transcript_reset, reset_policy);
            if let Some(handoff) = &handoff_from {
                emitter.append_turn(&task.id, Role::System, handoff_system_note(task, handoff));
            }
        }

        // Record the session handle before spawning, so even a crash keeps the
        // id (the transcript still shows captured stdout; the id survives).
        if let Some(sess) = &harness_session {
            emitter.mutate_control(|st| {
                if let Some(n) = st.nodes.get_mut(&task.id) {
                    n.session = Some(sess.clone());
                }
            });
        }

        // ZORI_* context first, connector/task env can override, then runtime
        // identity/control vars (which belong to zori and cannot be spoofed by
        // task env).
        let run_id = emitter.persistence_snapshot().run_id.clone();
        let mut env = artifacts::task_env(
            self.art.dirs.root(),
            &task_dir,
            &work_dir,
            self.art.project_dir.as_deref(),
        );
        crate::runner::env::extend_env_pairs(&mut env, execution_env.pairs());
        crate::runner::env::extend_env_pairs(&mut env, extra_env);
        env.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                crate::control::ENV_RUN_ID
                    | crate::control::ENV_NODE_ID
                    | crate::control::ENV_INVOCATION_ID
                    | crate::control::ENV_ENDPOINT
                    | crate::control::ENV_TOKEN
            )
        });
        env.push((crate::control::ENV_RUN_ID.into(), run_id.clone()));
        env.push((crate::control::ENV_NODE_ID.into(), task.id.clone()));
        if let Some(inv_id) = &token_grant.invocation_id {
            env.push((crate::control::ENV_INVOCATION_ID.into(), inv_id.clone()));
        }
        let agent_token = if let Some(ctrl) = self.control {
            let issued = ctrl.tokens.issue(crate::control::AgentClaims {
                run_id,
                node_id: task.id.clone(),
                scopes: token_grant.scopes,
                depth: token_grant.depth,
                invocation_id: token_grant.invocation_id.clone(),
            })?;
            env.push((crate::control::ENV_ENDPOINT.into(), ctrl.endpoint.clone()));
            env.push((crate::control::ENV_TOKEN.into(), issued.token().to_string()));
            Some(issued)
        } else {
            None
        };

        let pre_crew_diff = if capture_crew_diff {
            let cwd_c = cwd.clone();
            let dir_c = attempt_dir.clone();
            match tokio::task::spawn_blocking(move || {
                crate::crew::diff::capture_pre_snapshot(&cwd_c, &dir_c)
            })
            .await
            {
                Ok(Ok(snap)) => snap,
                Ok(Err(e)) => {
                    eprintln!(
                        "warning: crew pre-diff snapshot failed for '{}': {e:#}",
                        task.id
                    );
                    None
                }
                Err(e) => {
                    eprintln!(
                        "warning: crew pre-diff task panicked for '{}': {e:#}",
                        task.id
                    );
                    None
                }
            }
        } else {
            None
        };

        // Print-mode activity feeds the card independently of deadline policy.
        let coddy_live = matches!(harness_session.as_ref(), Some(SessionRef::Coddy { .. }));
        let extend = supervision.is_some_and(|s| s.extend_on_progress && conn.is_agent);
        let activity = Activity::new(harness_session.as_ref()).extend(extend);
        #[cfg(test)]
        if let Some(probe) = &self.pre_spawn_probe {
            probe(&task.id);
        }
        let ask_enabled = supervision.is_some_and(|s| {
            !summarizing && s.ask && !s.unattended && crate::watchdog::preamble_applies(conn)
        });
        let ask_timeout_secs = supervision.map_or(0, |s| s.ask_timeout_secs);
        let (out_res, acp_result) = if conn.acp {
            let resume_sid = match &harness_session {
                Some(SessionRef::Acp { harness, id }) if harness == &conn.id => Some(id.as_str()),
                _ => None,
            };
            let cost_baseline = match &harness_session {
                Some(SessionRef::Acp { harness, id }) if harness == &conn.id => emitter
                    .persistence_snapshot()
                    .acp_session_costs
                    .get(&conn.id)
                    .and_then(|by_session| by_session.get(id))
                    .copied(),
                _ => None,
            };
            let acp_spec =
                acp_exec::AcpHarnessSpec::new(&conn.id, conn.model_flag.is_none(), cost_baseline);
            match acp_exec::spawn_acp(
                &sp.program,
                &sp.argv,
                &prompt,
                &cwd,
                &env,
                acp_spec,
                timeout,
                &task.id,
                emitter,
                &attempt_start,
                extend.then_some(activity),
                resume_sid,
                task.model.as_deref(),
                effective_mode,
                ask_enabled,
                ask_timeout_secs,
                self.answers,
                stop,
            )
            .await
            {
                Ok(acp_out) => (
                    Ok(acp_out.tracked),
                    Some((
                        acp_out.reply,
                        acp_out.session_id,
                        acp_out.usage,
                        acp_out.stream_error,
                        acp_out.streamed_turn,
                        acp_out.unattended_asks,
                        acp_out.session_recreated,
                    )),
                ),
                Err(e) => (Err(e), None),
            }
        } else {
            let out = spawn_captured(
                &sp.program,
                &sp.argv,
                conn.prompt_via,
                sp.stdin_prompt.as_deref(),
                Some(&cwd),
                &env,
                timeout,
                &task.id,
                emitter,
                &attempt_start,
                (coddy_live || extend).then_some(activity),
                ask_enabled.then(|| conn.id.clone()),
                stop,
            )
            .await;
            (out, None)
        };

        drop(agent_token);
        drop(permit);

        let env_keys = env_keys(conn, task);
        let mut out = match out_res {
            Ok(out) => out,
            Err(e) => {
                let reason = format!("{e:#}");
                let _ = tokio::fs::write(attempt_dir.join("err.txt"), &reason).await;
                self.persist_attempt(
                    task,
                    &nonce,
                    &attempt_dir,
                    AttemptMeta {
                        harness: conn.id.clone(),
                        model: task.model.clone(),
                        argv: sp.argv,
                        env_keys,
                        status: "failed".into(),
                        exit_code: None,
                        started_at: emitter.persistence_snapshot().nodes[&task.id].started_at,
                        ended_at: Some(now_secs()),
                        cwd: Some(cwd),
                        prompt_sha256: artifacts::sha256_hex(prompt.as_bytes()),
                        invocation_id: invocation_id.clone(),
                        details: artifacts::AttemptDetails {
                            queued_at,
                            verdict: Some("driver-error".into()),
                            process: None,
                            ..Default::default()
                        },
                        runtime: Some(artifacts::AttemptRuntime::current()),
                    },
                    Some(reason),
                    None,
                    None,
                );
                return Err(e);
            }
        };
        // The spawn gate refused this attempt after admission: no child ever
        // started, so there is no execution span to close and no output to
        // judge. Account it like any other stop that landed before execution.
        if out.started_at.is_none() {
            let reason = stopped_before_execution(stop.is_shutdown());
            record_no_execution(self.art, emitter, task, TaskStatus::Stopped, &reason);
            return Ok(TurnOutcome::stopped_without_execution());
        }

        // Turn the raw capture into (a) what flows downstream and (b) the
        // transcript line. Only assistant text from JSONL goes downstream.
        let mut streamed_turn = false;
        let mut acp_unattended_asks: u32 = 0;
        let mut session_recreated = false;
        let opencode_watchdog = supervision.is_some_and(|s| s.ask || s.retry > 0 || s.nudges > 0);
        let (agent_reply, final_reply, resolved_session, stream_error, usage, accepted_warning) =
            if let Some((reply, acp_sid, acp_usage, acp_err, did_stream, perm_asks, recreated)) =
                acp_result
            {
                streamed_turn = did_stream;
                acp_unattended_asks = perm_asks;
                session_recreated = recreated;
                let sess = acp_sid.map(|id| SessionRef::Acp {
                    harness: conn.id.clone(),
                    id,
                });
                (
                    reply,
                    None,
                    sess.or(harness_session),
                    acp_err,
                    acp_usage,
                    None,
                )
            } else {
                let parsed =
                    parse_harness_output(&conn.id, &out, harness_session, opencode_watchdog);
                (
                    parsed.agent_reply,
                    parsed.final_reply,
                    parsed.resolved_session,
                    parsed.stream_error,
                    parsed.usage,
                    parsed.accepted_warning,
                )
            };
        let facts = Attempt {
            reply: final_reply.as_deref().unwrap_or(&agent_reply),
            success: (out.success || accepted_warning.is_some()) && !out.timed_out,
            timed_out: out.timed_out,
            exit_code: out.exit_code,
        };
        // Arbitrary command harnesses can legitimately produce files and no stdout.
        let supervision = supervision.filter(|_| crate::watchdog::preamble_applies(conn));
        let harness_verdict = match conn.id.as_str() {
            "coddy" => crate::watchdog::coddy_verdict(&facts, &out.stderr, summarizing),
            _ if !out.timed_out => stream_error.clone().map(Verdict::Retry),
            _ => None,
        };
        let verdict = harness_verdict.unwrap_or_else(|| {
            attempt_verdict(
                &facts,
                supervision.filter(|_| supervise_failures),
                resumable(&resolved_session),
            )
        });
        let verdict = question_verdict(
            emitter,
            &task.id,
            verdict,
            resumable(&resolved_session),
            supervision.is_some_and(|s| s.unattended),
        );
        // The operator's stop overrides whatever the truncated stream looked
        // like — a stopped attempt is never a failure and never retried.
        let verdict = if out.stopped {
            Verdict::Stopped
        } else {
            verdict
        };
        // Review (minor): when the JSONL stream also broke at the moment the
        // timeout fired, only the timeout reached the operator — the truncated
        // stream was visible nowhere but in stdout.log. Keep the timeout as the
        // head (its exact prefix is a stable contract: watchdog retries grep
        // it) and append the stream reason, so the attempt names both causes.
        let fail_reason = if out.stopped {
            Some(
                if out.shutdown {
                    "interrupted by zori shutdown"
                } else {
                    "stopped by operator"
                }
                .to_string(),
            )
        } else if out.timed_out {
            let mut reason = format!(
                "TIMED OUT after {}s (killed with its process group)",
                out.timeout.as_secs()
            );
            if let Some(se) = &stream_error {
                reason.push_str(&format!("; stream also failed: {se}"));
            }
            Some(reason)
        } else if !facts.success && stream_error.is_none() {
            Some(
                out.exit_code
                    .map(|c| format!("exited with code {c}"))
                    .unwrap_or_else(|| "killed by signal (no exit code)".into()),
            )
        } else {
            verdict_failure(&verdict)
        };
        // The verdict is known: release the leader's pid, and end any helper
        // that a failed or stopped attempt would otherwise leave running.
        out.finish_group(stop.is_fired() || fail_reason.is_some())
            .context("reaping the exited harness")?;
        let status = attempt_status(&verdict, fail_reason.is_some(), supervision);
        let stderr_final = if out.timed_out {
            let mut head = format!("TIMED OUT after {}s", out.timeout.as_secs());
            if let Some(se) = &stream_error {
                head.push_str(&format!(" (stream also failed: {se})"));
            }
            format!("{head}\n{}", out.stderr)
        } else if let Some(reason) = &fail_reason {
            format!("{reason}\n{}", out.stderr)
        } else if let Some(warning) = &accepted_warning {
            format!("{warning}\n{}", out.stderr)
        } else {
            out.stderr.clone()
        };

        let stderr_final = paths::workspace_stderr(stderr_final, fallback.as_deref());
        let unattended_asks =
            unattended_asks(supervision, &verdict, facts.reply).saturating_add(acp_unattended_asks);
        // Persist the full captured text, including on timeout:
        // one directory per attempt under the task's subtree, plus the
        // manifest record with the session handle a fork would need to resume.
        // Artifacts go down BEFORE the terminal status flips: a node reporting
        // Done/Failed while its meta.json is still missing lets a consumer that
        // wakes on the status read a half-written attempt dir.
        let _ = tokio::fs::write(attempt_dir.join("out.txt"), &agent_reply).await;
        if write_output_md {
            let _ = tokio::fs::write(attempt_dir.join("output.md"), &agent_reply).await;
        }
        let _ = tokio::fs::write(attempt_dir.join("err.txt"), &stderr_final).await;
        if (fail_reason.is_some() || accepted_warning.is_some())
            && matches!(
                conn.id.as_str(),
                "codex" | "opencode" | "claude" | "pi" | "qwen" | "agy"
            )
        {
            let _ = tokio::fs::write(attempt_dir.join("stdout.log"), &out.stdout).await;
        }
        let captured = paths::capture(checkout, &attempt_dir).await;
        let (crew_diff, crew_upstream) = if let Some(pre) = pre_crew_diff {
            let dir_c = attempt_dir.clone();
            match tokio::task::spawn_blocking(move || {
                crate::crew::diff::capture_post_diff(&pre, &dir_c)
            })
            .await
            {
                Ok(Ok(Some(diff))) => (diff.diff_path, diff.upstream),
                Ok(Ok(None)) => (None, None),
                Ok(Err(e)) => {
                    eprintln!(
                        "warning: crew post-diff capture failed for '{}': {e:#}",
                        task.id
                    );
                    (None, None)
                }
                Err(e) => {
                    eprintln!(
                        "warning: crew post-diff task panicked for '{}': {e:#}",
                        task.id
                    );
                    (None, None)
                }
            }
        } else {
            (None, None)
        };
        let session = resolved_session.clone().or_else(|| {
            emitter
                .persistence_snapshot()
                .nodes
                .get(&task.id)
                .and_then(|n| n.session.clone())
        });
        let ended_at = now_secs();
        let failure_info = fail_reason.as_ref().and_then(|_| {
            crate::watchdog::classify_failure(
                &conn.id,
                task.model.as_deref(),
                out.exit_code,
                out.timed_out,
                stream_error.as_deref(),
                &out.stderr,
                &verdict,
            )
        });
        if let Some(failure) = &failure_info {
            crate::limits::note_failure(&task.harness, task.model.as_deref(), failure);
        }
        self.persist_attempt(
            task,
            &nonce,
            &attempt_dir,
            AttemptMeta {
                harness: conn.id.clone(),
                model: task.model.clone(),
                argv: sp.argv,
                env_keys,
                status: status.label().to_string(),
                exit_code: out.exit_code,
                started_at: out.started_at,
                ended_at: Some(ended_at),
                cwd: Some(cwd),
                prompt_sha256: artifacts::sha256_hex(prompt.as_bytes()),
                invocation_id: invocation_id.clone(),
                details: artifacts::AttemptDetails {
                    queued_at,
                    verdict: Some(verdict_label(&verdict).into()),
                    process: out.process,
                    failure: failure_info.clone(),
                    handoff_from,
                    ..Default::default()
                },
                runtime: Some(artifacts::AttemptRuntime::current()),
            },
            fail_reason,
            Some(&agent_reply),
            session.clone(),
        );
        let _ = emitter.mutate_node_detail(&task.id, |n| {
            if resolved_session.is_some() {
                n.session = resolved_session.clone();
            }
            if streamed_turn {
                n.replace_last_agent_turn(agent_reply.clone());
            } else {
                n.push_turn(Role::Agent, agent_reply.clone());
            }
            if let Some(warning) = &accepted_warning {
                n.push_turn(
                    Role::System,
                    format!("[watchdog] Final answer accepted. OpenCode reported after the step finished: {warning}"),
                );
            }
            replace_output_for_policy(n, reset_policy, agent_reply.clone());
            replace_stderr_for_policy(n, reset_policy, stderr_final.clone());
            n.exit_code = out.exit_code;
            let metrics = n.metrics_mut();
            metrics.retries += u32::from(is_retry);
            metrics.asks = metrics.asks.saturating_add(unattended_asks);
            metrics.timeouts += u32::from(out.timed_out);
            if let Some(failure) = &failure_info {
                metrics.last_failure = Some(failure.clone());
            }
            metrics.record_usage(
                if conn.acp {
                    "acp"
                } else if conn.id == "codex" {
                    "codex"
                } else {
                    "best-effort"
                },
                usage.tokens.clone(),
                usage.cost_usd,
            );
            commit_attempt(n, status, &verdict, ended_at, reset_policy);
            n.progress.bytes = out.stdout.len();
            n.progress.activity_events = None;
        });
        Ok(TurnOutcome {
            nonce,
            attempt_dir,
            verdict,
            status,
            reply: agent_reply,
            stderr: stderr_final,
            session,
            session_recreated,
            usage,
            captured: captured?,
            crew_diff,
            crew_upstream,
            failure_info,
            started_at: out.started_at,
            ended_at,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn persist_attempt(
        &self,
        task: &Task,
        nonce: &str,
        attempt_dir: &Path,
        meta: AttemptMeta,
        error: Option<String>,
        reply: Option<&str>,
        session: Option<SessionRef>,
    ) {
        if let Err(e) = artifacts::write_meta(attempt_dir, &meta) {
            eprintln!(
                "warning: writing attempt metadata at {}: {e:#}",
                attempt_dir.display()
            );
        }
        self.art.manifest.record_attempt(
            &task.id,
            &meta.harness,
            task.model.clone(),
            task.optional,
            &task.depends_on,
            nonce,
            AttemptRecord {
                status: meta.status,
                error,
                exit_code: meta.exit_code,
                started_at: meta.started_at,
                ended_at: meta.ended_at,
                cwd: meta.cwd,
                session,
                out: reply.map(|text| OutFile {
                    path: self.art.dirs.relative(&attempt_dir.join("out.txt")),
                    sha256: artifacts::sha256_hex(text.as_bytes()),
                    bytes: text.len(),
                }),
                details: meta.details,
            },
        );
    }
}

async fn resolve_turn_input(input: TurnInput<'_>, context: PromptContext) -> Result<ResolvedTurn> {
    match input {
        TurnInput::Fresh { prompt, .. } => Ok(ResolvedTurn::Fresh {
            prompt: prompt(context).await?,
        }),
        TurnInput::Resume {
            session,
            message,
            transcript_source_node,
            allow_transcript_replay,
            ..
        } => Ok(ResolvedTurn::Resume {
            session,
            message: message(context).await?,
            transcript_source_node,
            allow_transcript_replay,
        }),
        TurnInput::CoddySummary {
            sessions_dir,
            session_id,
        } => Ok(ResolvedTurn::CoddySummary {
            sessions_dir,
            session_id,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Flow, Task, Workspace};
    use futures_util::FutureExt;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn echo_task(id: &str) -> Task {
        Task {
            husky: None,
            view: None,
            skills: vec![],
            watchdog: None,
            id: id.to_string(),
            role: None,
            read_only: false,
            harness: "echo".into(),
            model: None,
            in_field: "hi".into(),
            out: None,
            depends_on: vec![],
            allow_missing: vec![],
            failover: None,
            cwd: None,
            env: BTreeMap::new(),
            args: vec![],
            timeout_secs: None,
            spawned_by: None,
            reviews: None,
            continues: None,
            optional: false,
            pos: None,
            workspace: Some(Workspace::Task),
            permission_mode: None,
            check: None,
            condition: None,
            arm: None,
            runs: vec![],
            run_conditions: BTreeMap::new(),
            check_repeats: None,
            chat: None,
            team_context: None,
        }
    }

    fn echo_flow(task: &Task) -> Flow {
        Flow {
            orchestration: None,
            skills: vec![],
            skills_dirs: vec![],
            team_context: None,
            watchdog: None,
            name: "core-test".into(),
            mode: crate::config::FlowMode::Pipeline,
            crew: None,
            cwd: None,
            default_timeout_secs: Some(20),
            max_parallel: None,
            permission_mode: None,
            inputs: BTreeMap::new(),
            harnesses: BTreeMap::new(),
            tasks: vec![task.clone()],
            failover: None,
        }
    }

    struct CoreFixture {
        emitter: Emitter,
        art: RunArtifacts,
        sessions_dir: PathBuf,
        permits: Semaphore,
        answers: Arc<tokio::sync::Notify>,
    }

    fn fixture(test: &str, task: &Task) -> CoreFixture {
        let root = std::env::temp_dir().join(format!(
            "zori-core-test-{}-{}",
            std::process::id(),
            artifacts::new_run_id(test)
        ));
        std::fs::create_dir_all(&root).expect("test runs root");
        let flow = echo_flow(task);
        let plan = crate::runner::planning::plan(&flow).expect("plan");
        let wanted = artifacts::new_run_id(&flow.name);
        let (dir, id) = artifacts::reserve_run_dir(&root, &wanted).expect("reserve run dir");
        let tasks = flow
            .tasks
            .iter()
            .map(|t| {
                (
                    t.id.clone(),
                    t.harness.clone(),
                    t.model.clone(),
                    t.optional,
                    t.depends_on.clone(),
                )
            })
            .collect::<Vec<_>>();
        let emitter = Emitter::new(crate::state::RunState::new(
            id,
            flow.name.clone(),
            "test.yml".into(),
            Some(dir.clone()),
            plan.levels.clone(),
            &tasks,
        ));
        let art = RunArtifacts::adopt(&dir, &flow, &plan, &HashMap::new()).expect("artifacts");
        let sessions_dir = dir.join("sessions");
        CoreFixture {
            emitter,
            art,
            sessions_dir,
            permits: Semaphore::new(1),
            answers: Arc::new(tokio::sync::Notify::new()),
        }
    }

    impl CoreFixture {
        fn core<'a>(&'a self) -> ExecutionCore<'a> {
            ExecutionCore::new(
                &self.emitter,
                &self.art,
                None,
                &self.sessions_dir,
                &self.permits,
                &self.answers,
                None,
                20,
                None,
            )
        }
    }

    fn echo_connector() -> Connector {
        connectors::resolve("echo", None).expect("echo connector")
    }

    fn fresh_input<'a>(text: &'a str, reset_policy: ResetPolicy) -> TurnInput<'a> {
        TurnInput::Fresh {
            prompt: Box::new(move |_ctx| {
                let text = text.to_string();
                async move { Ok(text) }.boxed()
            }),
            reset_policy,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn request<'a>(
        task: &'a Task,
        conn: &'a Connector,
        input: TurnInput<'a>,
        nonce: &'a str,
        stop: &'a StopSet,
        invocation_id: Option<String>,
    ) -> TurnRequest<'a> {
        TurnRequest {
            task,
            conn,
            input,
            nonce_hint: nonce,
            workspace: WorkspaceStrategy::Pipeline {
                deps: vec![],
                fresh_workspace: true,
            },
            token_grant: TokenGrant::default(),
            extra_env: vec![],
            permission_mode: None,
            supervision: None,
            supervise_failures: false,
            stop,
            invocation_id,
            write_output_md: false,
            handoff_from: None,
        }
    }

    #[tokio::test]
    async fn echo_turn_records_legacy_pipeline_shape() {
        let task = echo_task("w");
        let conn = echo_connector();
        let fix = fixture("legacy", &task);
        let stop = StopSet::default();
        let outcome = fix
            .core()
            .execute_turn(request(
                &task,
                &conn,
                fresh_input("hello core", ResetPolicy::PipelineFull),
                "r0",
                &stop,
                None,
            ))
            .await
            .expect("echo turn");
        assert_eq!(outcome.status, TaskStatus::Done);
        assert_eq!(outcome.verdict, Verdict::Ok);
        assert_eq!(outcome.reply, "hello core");
        assert_eq!(outcome.nonce, "r0");
        for file in ["prompt.txt", "out.txt", "err.txt"] {
            assert!(outcome.attempt_dir.join(file).exists(), "{file} is written");
        }
        assert!(
            !outcome.attempt_dir.join("output.md").exists(),
            "Pipeline turns do not write output.md (Crew-only contract)"
        );
        assert_eq!(
            std::fs::read_to_string(outcome.attempt_dir.join("out.txt")).unwrap(),
            "hello core"
        );

        let node = &fix.emitter.snapshot().nodes["w"];
        assert_eq!(node.output, "hello core");
        assert!(
            matches!(node.session, Some(SessionRef::Echo)),
            "echo turns record the echo session handle"
        );
        assert_eq!(node.attempts.len(), 1);
        let span = &node.attempts[0];
        assert_eq!(span.status.as_deref(), Some("done"));
        assert_eq!(span.verdict.as_deref(), Some("accepted"));
        assert!(
            span.nonce.is_none() && span.invocation_id.is_none(),
            "Pipeline spans carry no attempt identity"
        );
        assert!(
            span.turn_start.is_none() && span.turn_end.is_none(),
            "Pipeline spans carry no detail-slice offsets"
        );

        let manifest = fix.art.manifest.snapshot();
        let record = &manifest.tasks["w"].attempts["r0"];
        assert_eq!(record.status, "done");
        assert!(
            record.out.is_some(),
            "the manifest keeps the output artifact"
        );
    }

    #[tokio::test]
    async fn pipeline_policy_replaces_output_between_turns() {
        let task = echo_task("w");
        let conn = echo_connector();
        let fix = fixture("replace", &task);
        let stop = StopSet::default();
        for (nonce, text) in [("r0", "first"), ("r1", "second")] {
            fix.core()
                .execute_turn(request(
                    &task,
                    &conn,
                    fresh_input(text, ResetPolicy::PipelineFull),
                    nonce,
                    &stop,
                    None,
                ))
                .await
                .expect("echo turn");
        }
        let node = &fix.emitter.snapshot().nodes["w"];
        assert_eq!(
            node.output, "second",
            "Pipeline output is the latest attempt's replacement value"
        );
        assert_eq!(node.attempts.len(), 2);
    }

    #[tokio::test]
    async fn crew_policy_keeps_history_and_tags_spans() {
        let task = echo_task("w");
        let conn = echo_connector();
        let fix = fixture("crewhist", &task);
        let stop = StopSet::default();
        for (nonce, text) in [("r0", "first"), ("r1", "second")] {
            fix.core()
                .execute_turn(request(
                    &task,
                    &conn,
                    fresh_input(text, ResetPolicy::CrewKeepHistory),
                    nonce,
                    &stop,
                    Some("inv-1".to_string()),
                ))
                .await
                .expect("echo turn");
        }
        let node = &fix.emitter.snapshot().nodes["w"];
        assert_eq!(
            node.output, "first\n\nsecond",
            "Crew output accumulates the participant's turn history"
        );
        assert_eq!(node.attempts.len(), 2);
        let span = &node.attempts[1];
        assert_eq!(span.nonce.as_deref(), Some("r1"));
        assert_eq!(span.invocation_id.as_deref(), Some("inv-1"));
        assert_eq!(
            span.turn_start,
            Some(1),
            "the second turn starts after the first agent reply"
        );
        assert_eq!(
            span.turn_end,
            Some(2),
            "the second turn ends after its own reply"
        );
        assert!(
            span.thought_start.is_some() && span.tool_start.is_some(),
            "all detail slices are bounded for Crew spans"
        );
    }

    #[tokio::test]
    async fn crew_turn_writes_output_md_when_requested() {
        let task = echo_task("w");
        let conn = echo_connector();
        let fix = fixture("outputmd", &task);
        let stop = StopSet::default();
        let mut req = request(
            &task,
            &conn,
            fresh_input("report body", ResetPolicy::CrewKeepHistory),
            "r0",
            &stop,
            Some("inv-1".to_string()),
        );
        req.write_output_md = true;
        let outcome = fix.core().execute_turn(req).await.expect("echo turn");
        assert_eq!(
            std::fs::read_to_string(outcome.attempt_dir.join("output.md")).unwrap(),
            "report body",
            "Crew persist contract: output.md is always written when requested"
        );
    }

    #[test]
    fn history_detail_text_appends_without_duplicating() {
        assert_eq!(history_detail_text("", "a".to_string()), "a");
        assert_eq!(
            history_detail_text("a", "b".to_string()),
            "a\n\nb",
            "a new turn's text appends with a blank-line separator"
        );
        assert_eq!(
            history_detail_text("a", "a\n\nb".to_string()),
            "a\n\nb",
            "re-applying an already-accumulated text is idempotent"
        );
        assert_eq!(
            history_detail_text("a", String::new()),
            "a",
            "an empty turn never erases the accumulated history"
        );
    }

    #[test]
    fn stop_reasons_distinguish_shutdown_from_operator() {
        assert_eq!(
            stopped_before_execution(true),
            "interrupted by zori shutdown before the attempt started"
        );
        assert_eq!(
            stopped_before_execution(false),
            "stopped: stopped by operator before the attempt started"
        );
    }

    #[test]
    fn workspace_error_verdict_names_plain_driver_errors() {
        let error = anyhow::anyhow!("no such directory");
        assert_eq!(workspace_error_verdict(&error), "driver-error");
    }

    #[test]
    fn attempt_status_maps_verdicts_like_the_legacy_driver() {
        assert_eq!(
            attempt_status(&Verdict::Stopped, false, None),
            TaskStatus::Stopped
        );
        assert_eq!(attempt_status(&Verdict::Ok, false, None), TaskStatus::Done);
        assert_eq!(attempt_status(&Verdict::Ok, true, None), TaskStatus::Failed);
        let mut settings = Settings::defaults();
        assert_eq!(
            attempt_status(&Verdict::Ask("q".into()), false, Some(&settings)),
            TaskStatus::Waiting,
            "interactive asks park the node"
        );
        settings.unattended = true;
        assert_eq!(
            attempt_status(&Verdict::Ask("q".into()), false, Some(&settings)),
            TaskStatus::Done,
            "unattended asks do not park the node"
        );
    }

    #[test]
    fn parse_harness_output_passes_unknown_harnesses_through() {
        let out = TrackedOutcome {
            started_at: Some(1),
            process: None,
            stdout: "raw output".into(),
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
            timeout: Duration::from_secs(1),
            success: true,
            stopped: false,
            shutdown: false,
            exited_group: None,
        };
        let parsed = parse_harness_output("shh", &out, None, false);
        assert_eq!(parsed.agent_reply, "raw output");
        assert!(parsed.stream_error.is_none());
        assert!(parsed.resolved_session.is_none());
    }

    #[test]
    fn parse_harness_output_reads_codex_reply_and_session() {
        let stdout = concat!(
            "{\"type\":\"thread.started\",\"thread_id\":\"th-1\"}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"line one\"}}\n",
            "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"line two\"}}\n",
            "{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":2}}\n",
        );
        let out = TrackedOutcome {
            started_at: Some(1),
            process: None,
            stdout: stdout.into(),
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
            timeout: Duration::from_secs(1),
            success: true,
            stopped: false,
            shutdown: false,
            exited_group: None,
        };
        let parsed = parse_harness_output("codex", &out, None, false);
        assert_eq!(parsed.agent_reply, "line one\n\nline two");
        assert_eq!(parsed.final_reply.as_deref(), Some("line two"));
        assert!(
            matches!(
                parsed.resolved_session,
                Some(SessionRef::Codex { ref thread_id }) if thread_id == "th-1"
            ),
            "the codex thread id becomes the resumable session handle"
        );
        assert!(parsed.stream_error.is_none(), "complete stream: {stdout}");
    }

    #[test]
    fn parse_harness_output_flags_truncated_codex_streams() {
        let stdout = "{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"partial\"}}\n";
        let out = TrackedOutcome {
            started_at: Some(1),
            process: None,
            stdout: stdout.into(),
            stderr: String::new(),
            exit_code: Some(0),
            timed_out: false,
            timeout: Duration::from_secs(1),
            success: true,
            stopped: false,
            shutdown: false,
            exited_group: None,
        };
        let parsed = parse_harness_output("codex", &out, None, false);
        assert_eq!(
            parsed.stream_error.as_deref(),
            Some("Codex stream ended before turn.completed")
        );
    }
}
