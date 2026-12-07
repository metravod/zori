use super::*;

/// Append-only line buffer shared between a reader and the capture loop, so a
/// killed child still leaves its partial output for the artifact files.
#[derive(Clone, Default)]
struct SharedBuf {
    text: Arc<StdMutex<String>>,
    nbytes: Arc<AtomicUsize>,
    nlines: Arc<AtomicUsize>,
    last: Arc<StdMutex<String>>,
}

impl SharedBuf {
    fn push_line(&self, line: &str) {
        self.nbytes.fetch_add(line.len() + 1, Ordering::Relaxed);
        self.nlines.fetch_add(1, Ordering::Relaxed);
        let mut g = self.text.lock().unwrap();
        g.push_str(line);
        g.push('\n');
        if !line.trim().is_empty() {
            *self.last.lock().unwrap() = line.trim().chars().take(160).collect();
        }
    }
    fn last(&self) -> String {
        self.last.lock().unwrap().clone()
    }
    fn bytes(&self) -> usize {
        self.nbytes.load(Ordering::Relaxed)
    }
    fn lines(&self) -> usize {
        self.nlines.load(Ordering::Relaxed)
    }
    fn snapshot(&self) -> String {
        self.text.lock().unwrap().clone()
    }
}

/// Read a child stream line by line, appending each line to the shared buffer.
/// Output is not echoed line-by-line (parallel tasks interleave); the per-task
/// status line summarises and the run dir keeps the full text.
async fn read_stream<S>(stream: S, buf: SharedBuf)
where
    S: tokio::io::AsyncRead + Unpin,
{
    read_stream_with(stream, buf, |_| {}).await;
}

async fn read_stream_with<S: tokio::io::AsyncRead + Unpin>(
    stream: S,
    buf: SharedBuf,
    mut on_line: impl FnMut(&str),
) {
    let mut reader = BufReader::new(stream).lines();
    while let Ok(Some(line)) = reader.next_line().await {
        buf.push_line(&line);
        on_line(&line);
    }
}

pub(super) fn first_line(s: &str) -> String {
    let line = s.trim().lines().next().unwrap_or("").trim();
    if line.is_empty() {
        "(empty)".to_string()
    } else {
        // take() over chars: byte-slicing can split a multibyte UTF-8 char.
        let mut short: String = line.chars().take(80).collect();
        if line.chars().count() > 80 {
            short.push('…');
        }
        short
    }
}

/// Start reading output before feeding stdin. On timeout, kill the process
/// group before draining with a bounded grace period so partial output is
/// available even after a kill. The `stop` flag does the same on the
/// operator's click, flagged in the outcome so the attempt settles `Stopped`.
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_captured(
    program: &str,
    argv: &[String],
    prompt_via: PromptVia,
    stdin_prompt: Option<&str>,
    cwd: Option<&Path>,
    env: &[(String, String)],
    timeout: Duration,
    node_id: &str,
    emitter: &Emitter,
    mut activity: Option<Activity>,
    question_harness: Option<String>,
    stop: &StopSet,
) -> Result<TrackedOutcome> {
    let mut cmd = Command::new(program);
    cmd.args(&argv[1..]); // argv[0] is the program
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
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
        return Ok(TrackedOutcome {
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
        });
    };
    let group = GroupRegistration::register(child.id());
    let started_at = now_secs();
    emitter.start_execution(node_id, started_at);

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("no stdout handle"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("no stderr handle"))?;
    let out_buf = SharedBuf::default();
    let err_buf = SharedBuf::default();
    let observer = question_harness.map(|harness| (emitter.clone(), harness));
    let stdout = ObservedOutput(stdout, activity.as_ref().map(|a| a.stdout.clone()));
    let question_node = node_id.to_owned();
    let mut plain_text_fence = None;
    let mut agy_delta_buf = String::new();
    let mut stdout_task = tokio::spawn(read_stream_with(stdout, out_buf.clone(), move |line| {
        let Some((emitter, harness)) = &observer else {
            return;
        };
        match harness.as_str() {
            "codex" => {
                for text in connectors::parse_codex_jsonl(line).agent_messages {
                    publish_questions(emitter, &question_node, &text, &mut None);
                }
            }
            "opencode" => {
                for text in connectors::parse_opencode_jsonl(line).agent_texts {
                    publish_questions(emitter, &question_node, &text, &mut None);
                }
            }
            "claude" => {
                for text in connectors::parse_claude_jsonl(line).agent_texts {
                    publish_questions(emitter, &question_node, &text, &mut plain_text_fence);
                }
            }
            "pi" => {
                for text in connectors::parse_pi_jsonl(line).agent_texts {
                    publish_questions(emitter, &question_node, &text, &mut None);
                }
            }
            "qwen" => {
                for text in connectors::parse_qwen_jsonl(line).agent_texts {
                    publish_questions(emitter, &question_node, &text, &mut None);
                }
            }
            "agy" => {
                let (delta, flush) = connectors::agy_live_delta(line);
                if let Some(delta) = delta {
                    agy_delta_buf.push_str(&delta);
                    while let Some(pos) = agy_delta_buf.find('\n') {
                        let complete: String = agy_delta_buf.drain(..=pos).collect();
                        publish_questions(
                            emitter,
                            &question_node,
                            &complete,
                            &mut plain_text_fence,
                        );
                    }
                }
                if flush && !agy_delta_buf.is_empty() {
                    let rest = std::mem::take(&mut agy_delta_buf);
                    publish_questions(emitter, &question_node, &rest, &mut plain_text_fence);
                }
            }
            _ => publish_questions(emitter, &question_node, line, &mut plain_text_fence),
        }
    }));
    let mut stderr_task = tokio::spawn(read_stream(stderr, err_buf.clone()));

    // A child that never drains a big prompt is still subject to the deadline.
    let start = Instant::now();
    let timer_start = tokio::time::Instant::now();
    let mut deadline = timer_start + timeout;
    let mut timed_out = false;
    let mut stopped = false;
    let mut shutdown = false;

    let mut ticker = tokio::time::interval(Duration::from_secs(HEARTBEAT_SECS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;

    // The card's live line: the newest human-readable output, preferring
    // stdout unless it is a JSON event stream.
    let activity_line = || {
        let out = out_buf.last();
        if out.is_empty() || out.starts_with('{') {
            err_buf.last()
        } else {
            out
        }
    };
    // Coddy print-mode keeps its pipes silent until the final answer, so a
    // live session view (polled every LIVE_SECS) is the only signal while
    // it works; when present it wins over the pipe view, and the last one
    // is kept between events so the card never flickers back to zero.
    let mut session_live: Option<SessionLive> = None;
    let mut devin_live: Option<DevinLive> = None;
    let push_progress = |secs: u64, session: Option<&SessionLive>, devin: Option<&DevinLive>| {
        let (bytes, lines, last) = match session {
            Some(s) => (s.bytes as usize, s.messages, s.line.clone()),
            None => (out_buf.bytes(), out_buf.lines(), activity_line()),
        };
        emitter.mutate(|st| {
            if let Some(n) = st.nodes.get_mut(node_id) {
                n.progress.bytes = bytes;
                n.progress.lines = lines;
                n.progress.elapsed_secs = secs;
                if let Some(d) = devin {
                    n.progress.activity_events = Some(d.events);
                    n.progress.activity.clone_from(&d.line);
                } else if !last.is_empty() {
                    n.progress.activity = last.clone();
                }
            }
        });
    };
    let mut live = tokio::time::interval(Duration::from_secs(LIVE_SECS));
    live.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    live.tick().await;

    let mut exit_res = None;
    {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("no stdin handle"))?;
        let wait = groups::wait_for_exit(&mut child);
        tokio::pin!(wait);
        if matches!(prompt_via, PromptVia::Stdin) {
            // A descendant may keep stdin open after the harness exits. Observe
            // the leader here too, before classifying a timeout or shutdown.
            tokio::select! {
                biased;
                r = &mut wait => exit_res = Some(r),
                r = stdin.write_all(stdin_prompt.unwrap_or("").as_bytes()) => {
                    if let Err(e) = r {
                        if e.kind() != std::io::ErrorKind::BrokenPipe {
                            emitter.emit(RunEvent::Notice(node_id, &format!("stdin write error: {e}")));
                        }
                    }
                }
                _ = stop.fired() => {
                    stopped = true;
                    shutdown = stop.is_shutdown();
                }
                _ = tokio::time::sleep_until(deadline) => {
                    emitter.emit(RunEvent::Notice(node_id, &format!("TIMED OUT feeding stdin ({}s)", timeout.as_secs())));
                    timed_out = true;
                }
            }
        }
        drop(stdin);
        while exit_res.is_none() && !timed_out && !stopped {
            tokio::select! {
                biased;
                r = &mut wait => { exit_res = Some(r); break; }
                _ = stop.fired() => {
                    shutdown = stop.is_shutdown();
                    let reason = if shutdown {
                        "zori shutdown — killing group"
                    } else {
                        "stopped by operator — killing group"
                    };
                    emitter.emit(RunEvent::Notice(node_id, reason));
                    stopped = true;
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let evidence = activity.as_mut().and_then(|a| a.take_recent(Instant::now(), std::time::SystemTime::now()));
                    if let Some(reason) = evidence {
                        deadline = tokio::time::Instant::now() + EXTENSION;
                        let note = format!("[watchdog] {reason}. Deadline extended by 10 minutes.");
                        emitter.emit(RunEvent::Notice(node_id, &note));
                        emitter.append_turn(node_id, Role::System, note);
                        emitter.mutate(|st| if let Some(n) = st.nodes.get_mut(node_id) { n.nudges.push(now_secs()) });
                    } else {
                        timed_out = true;
                    }
                }
                _ = ticker.tick() => {
                    let secs = start.elapsed().as_secs();
                    // Transcript bytes while a coddy session is the only output;
                    // pipe bytes for every harness that streams.
                    emitter.emit(RunEvent::Progress(node_id, secs,
                        session_live.as_ref().map_or(out_buf.bytes(), |s| s.bytes as usize)));
                    push_progress(secs, session_live.as_ref(), devin_live.as_ref());
                }
                _ = live.tick() => {
                    if let Some(activity) = &mut activity {
                        if let Some(fresh) = activity.poll() {
                            session_live = Some(fresh);
                        }
                        if let Some(fresh) = activity.poll_devin() {
                            devin_live = Some(fresh);
                        }
                    }
                    push_progress(start.elapsed().as_secs(), session_live.as_ref(), devin_live.as_ref());
                }
            }
        }
    }

    let timeout = deadline.duration_since(timer_start);
    if timed_out {
        emitter.emit(RunEvent::Notice(
            node_id,
            &format!("TIMED OUT after {}s — killing group", timeout.as_secs()),
        ));
    }
    if timed_out || stopped || matches!(exit_res, Some(Err(_))) {
        group.kill_group().await;
        // Also terminates the direct child on platforms without process groups.
        let _ = child.start_kill();
    }
    #[cfg(unix)]
    if matches!(exit_res, Some(Ok(false))) {
        // A failed harness must not leave tools running into the fresh retry.
        group.kill_remaining();
    }

    // The process is over: close the execution span before the drain, so
    // `Supervising` covers only output collection and the verdict — never
    // child time. An attempt span exists because the spawn succeeded.
    let execution_ended_at = now_secs();
    emitter.end_execution(node_id, execution_ended_at);

    let drain = async {
        let _ = tokio::join!(&mut stdout_task, &mut stderr_task);
    };
    {
        tokio::pin!(drain);
        tokio::select! {
            biased;
            _ = &mut drain => {}
            _ = stop.fired(), if !stopped && !timed_out => {
                // The leader exited independently. Keep its verdict, but end
                // the remaining group before releasing the pid or retrying.
                group.kill_group().await;
                let _ = tokio::time::timeout(Duration::from_secs(2), drain).await;
            }
            _ = tokio::time::sleep(Duration::from_secs(10)) => {
                #[cfg(unix)]
                group.kill_remaining();
            }
        }
    }
    stdout_task.abort();
    stderr_task.abort();

    push_progress(start.elapsed().as_secs(), None, devin_live.as_ref());

    let stdout_text = out_buf.snapshot();
    let stderr_text = err_buf.snapshot();

    // `exit_code` is what the verdict logic may trust (none after a stop or
    // timeout kill); `process` records the observed leader exit separately.
    let (exit_code, process, exited_group) = if matches!(exit_res, Some(Ok(true))) {
        // The protocol can report failure after a zero exit. Keep the leader
        // unreaped until exec_once knows whether its helpers may survive; its
        // exit is already known to be a clean status 0.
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
        let reaped = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
        let status = if timed_out || stopped {
            // Preserve the stop or timeout verdict even if reaping yields no status.
            reaped.ok().and_then(|r| r.ok())
        } else {
            exit_res.expect("observed child exit")?;
            Some(reaped.with_context(|| format!("reaping '{node_id}'"))??)
        };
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

    Ok(TrackedOutcome {
        started_at: Some(started_at),
        process,
        stdout: stdout_text,
        stderr: stderr_text,
        exit_code,
        timed_out,
        timeout,
        success: exit_code == Some(0),
        stopped,
        shutdown,
        exited_group,
    })
}
