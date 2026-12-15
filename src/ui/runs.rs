use super::*;

#[derive(Serialize)]
pub(super) struct RunSummary {
    chat_title: Option<String>,
    launched_run: Option<String>,
    run_id: String,
    flow_name: String,
    status: String,
    updated_at: u64,
    nodes: usize,
}

pub(super) async fn list_runs(
    State(state): State<std::sync::Arc<AppState>>,
) -> Json<Vec<RunSummary>> {
    // Review (minor): take the emitter handles out and release the registry
    // guard BEFORE touching any per-run lock. The old shape held the shared
    // `state.runs` mutex across emitter.snapshot() for every run — snapshot
    // takes each run's own mutex, and a panic under that guard (a mutate
    // closure, a future summary-builder regression) would unwind with the
    // registry guard still alive, poisoning the shared mutex so every later
    // handler that locks `state.runs` (lookup, boot, this route) died with
    // it. One run's panic must stay contained to that run.
    let emitters: Vec<Emitter> = runs_guard(&state.runs)
        .values()
        .map(|m| m.emitter.clone())
        .collect();
    let mut out: Vec<RunSummary> = emitters
        .iter()
        .map(|emitter| {
            let s = emitter.snapshot();
            RunSummary {
                launched_run: s
                    .nodes
                    .get("chat")
                    .filter(|_| s.is_chat)
                    .and_then(|n| n.proposal.as_ref()?.run_id.clone()),
                chat_title: s.is_chat.then(|| {
                    s.nodes
                        .get("chat")
                        .and_then(|n| n.turns.first())
                        .map(|t| {
                            t.text
                                .trim()
                                .chars()
                                .take(48)
                                .map(|c| if c.is_whitespace() { ' ' } else { c })
                                .collect()
                        })
                        .unwrap_or_default()
                }),
                run_id: s.run_id,
                flow_name: s.flow_name,
                status: format!("{:?}", s.status).to_lowercase(),
                updated_at: s.updated_at,
                nodes: s.nodes.len(),
            }
        })
        .collect();
    out.sort_by_key(|r| std::cmp::Reverse(r.updated_at));
    Json(out)
}

pub(super) async fn boot(
    State(state): State<std::sync::Arc<AppState>>,
    Json(req): Json<BootReq>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let text = std::fs::read_to_string(&req.path).map_err(|e| {
        ApiError(
            StatusCode::BAD_REQUEST,
            format!("reading {}: {e}", req.path),
        )
    })?;
    let inputs = req.inputs.into_iter().collect::<Vec<_>>();
    let run_id = boot_flow(state, &text, Some(req.path.into()), inputs, None)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    Ok(Json(json!({ "run_id": run_id })))
}

pub(super) async fn get_run(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<Json<RunState>, ApiError> {
    let m = lookup(&state, &id)?;
    Ok(Json(m.emitter.snapshot()))
}

pub(super) async fn events(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: axum::http::Extensions,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let m = lookup(&state, &id)?;
    let emitter = m.emitter.clone();
    let rx = emitter.subscribe();
    let current = emitter.snapshot();
    let agent_digest = extensions
        .get::<crate::control::AgentTokenDigest>()
        .map(|digest| digest.0);
    let token_store = state.agent_tokens.clone();
    let token_active =
        move || agent_digest.is_none_or(|digest| token_store.is_digest_active(&digest));

    // Fold the broadcast (tokio) into a `futures::Stream` (axum SSE). The
    // channel carries whole snapshots, so each frame is self-contained: the
    // browser re-renders from the latest it holds. A lagged receiver refetches
    // via GET and simply misses a frame; Closed ends the stream. Agent bearer
    // credentials are re-checked while the stream is open: revocation must not
    // leave a pre-revocation connection streaming fresh run data forever.
    let shutdown = state.shutdown.clone();
    let stream = async_stream::stream! {
        if token_active() {
            yield Ok(snap_event(&current));
            let mut rx = rx;
            let mut revocation_tick = tokio::time::interval(std::time::Duration::from_secs(1));
            revocation_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.fired() => break,
                    _ = revocation_tick.tick() => {
                        if !token_active() {
                            break;
                        }
                    }
                    msg = rx.recv() => match msg {
                        Ok(snap) => {
                            if !token_active() {
                                break;
                            }
                            yield Ok(snap_event(&snap));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn snap_event(snap: &RunState) -> Event {
    // Whole-state snapshot per frame; the browser is a pure function of this.
    Event::default()
        .event("state")
        .json_data(snap)
        .unwrap_or_default()
}

pub(super) async fn transcript(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, node)): AxPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let snap = m.emitter.snapshot();
    let n = snap
        .nodes
        .get(&node)
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")))?;
    Ok(Json(json!({
        "node": node,
        "harness": n.harness,
        "model": n.model,
        "status": n.status,
        "turns": n.turns,
    })))
}

/// Only the console that owns this run may recover or persist its snapshots.
/// The kernel releases the lock even if that console is killed mid-attempt.
pub(super) fn lock_run_directory(dir: &Path) -> anyhow::Result<std::fs::File> {
    #[cfg(unix)]
    let lock = std::fs::File::open(dir)?;
    #[cfg(not(unix))]
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".console.lock"))?;
    lock.try_lock()
        .with_context(|| format!("cannot take ownership of {}", dir.display()))?;
    Ok(lock)
}

pub(super) async fn write_state_snapshot(path: &Path, snap: &RunState) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(snap)?;
    // write-then-rename so a crash mid-write never truncates a
    // previously-good state.json.
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, &json).await?;
    tokio::fs::rename(tmp, path).await
}

/// Spawn a task that writes each snapshot to `<dir>/state.json` until the
/// channel closes (the run's emitter is dropped). The returned handle can ask
/// the writer to drain every already-queued snapshot and acknowledge — the
/// shutdown path relies on that instead of racing an asynchronous write.
pub(super) fn spawn_persister(
    mut rx: broadcast::Receiver<RunState>,
    dir: PathBuf,
    ownership: std::fs::File,
) -> PersisterHandle {
    let (flush_tx, mut flush_rx) =
        tokio::sync::mpsc::unbounded_channel::<tokio::sync::oneshot::Sender<std::io::Result<()>>>();
    let done = std::sync::Arc::new(tokio::sync::Notify::new());
    let done_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let task_done = done.clone();
    let task_done_flag = done_flag.clone();
    tokio::spawn(async move {
        let path = dir.join("state.json");
        let mut dirty = None;
        loop {
            let ack = tokio::select! {
                biased;
                Some(ack) = flush_rx.recv() => Some(ack),
                msg = rx.recv() => match msg {
                    Ok(snap) => { dirty = Some(snap); None }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            loop {
                match rx.try_recv() {
                    Ok(snap) => dirty = Some(snap),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            let result = if let Some(snap) = &dirty {
                let result = write_state_snapshot(&path, snap).await;
                match &result {
                    Ok(()) => dirty = None,
                    Err(e) => eprintln!("warning: writing {}: {e}", path.display()),
                }
                result
            } else {
                Ok(())
            };
            if let Some(ack) = ack {
                let _ = ack.send(result);
            }
        }
        // Unlock explicitly before closing the fd: under heavy parallel fork/exec
        // activity a child briefly inherits O_CLOEXEC fds before execve, so a
        // bare close() alone would leave flock held until exec completes.
        let _ = ownership.unlock();
        drop(ownership);
        task_done_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        task_done.notify_waiters();
    });
    PersisterHandle {
        flush_tx,
        done,
        done_flag,
    }
}

/// The run's *effective* inputs as recorded in `manifest.json` (flow defaults
/// merged with whatever boot overrode). Re-deriving them from YAML alone loses
/// keys supplied only at launch — a task referencing such a key then fails
/// `unknown reference` after a restart, and an overridden key silently reverts
/// to its default (review M2). A run with no readable manifest returns empty,
/// keeping the old behaviour: `TrackedRun::new` falls back to YAML defaults.
/// A corrupt manifest is also empty-with-a-warning: reloading the run must
/// not hinge on one file, and load_or_init (which refuses to clobber) covers
/// the write path.
pub(super) fn manifest_run_inputs(dir: &Path, run_id: &str) -> Vec<(String, String)> {
    let path = dir.join("manifest.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<crate::artifacts::Manifest>(&text) {
            Ok(m) => m.inputs.into_iter().collect(),
            Err(e) => {
                eprintln!(
                    "warning: run '{run_id}': unreadable manifest.json ({e}) — falling back to flow defaults for inputs"
                );
                Vec::new()
            }
        },
        Err(_) => Vec::new(),
    }
}

/// Reload a run from a `<dir>/state.json` written by a previous server. The
/// transcript, node statuses and session handles survive; any node that was
/// `Running` at shutdown cannot resume (its child is gone) and comes back
/// `Stale` so the human re-runs it. Registered under the stored run id.
pub async fn load_run(state: std::sync::Arc<AppState>, dir: &Path) -> anyhow::Result<String> {
    use anyhow::Context;
    let ownership = lock_run_directory(dir)?;
    let text = tokio::fs::read_to_string(dir.join("state.json"))
        .await
        .with_context(|| format!("reading {}/state.json", dir.display()))?;
    let mut snap: RunState = serde_json::from_str(&text).context("parsing state.json")?;

    anyhow::ensure!(
        dir.file_name() == Some(std::ffi::OsStr::new(&snap.run_id)),
        "stored run id '{}' does not match run directory {}",
        snap.run_id,
        dir.display()
    );
    let flow_text = tokio::fs::read_to_string(&snap.flow_path)
        .await
        .with_context(|| format!("flow file missing: {}", snap.flow_path.display()))?;
    let mut flow: Flow = serde_yaml::from_str(&flow_text).context("parsing flow")?;
    if !flow_text.starts_with(crate::husky::SNAPSHOT_HEADER) {
        crate::husky::expand(&mut flow).map_err(|errors| anyhow::anyhow!(errors.join("; ")))?;
    }
    validate_harness_presence(&flow)?;
    let plan = plan(&flow)?;

    // No scheduler survives a restart. Queued nodes also need a manual
    // retry, or they would forever block their failed ancestors from rerunning.
    // Directly editing the loaded snapshot bypasses the Emitter's transition
    // hooks, so close their open attempt spans and finish timestamps here —
    // otherwise a crashed server reloads into a terminal-looking node whose
    // timeline still contains a zombie open attempt.
    let mut interrupted = false;
    let recovered_at = epoch_secs();
    for n in snap.nodes.values_mut() {
        if !n.status.is_terminal() {
            interrupted = true;
            n.status = TaskStatus::Stale;
            n.ask = None;
            let reason = "interrupted by zori shutdown or restart; marked stale on reload";
            n.stderr = if n.stderr.is_empty() {
                reason.to_owned()
            } else {
                format!("{reason}\n{}", n.stderr)
            };
            n.recovered_at = Some(recovered_at);
            n.finished_at = Some(recovered_at);
            for a in n.attempts.iter_mut().filter(|a| a.ended_at.is_none()) {
                a.ended_at = Some(recovered_at);
                a.status = Some(TaskStatus::Stale.label().to_string());
            }
            for q in &mut n.questions {
                q.closed = true;
            }
        }
    }
    // A pending action whose requesting node was interrupted can no longer
    // be treated as that node's live proposal. Actions requested by already
    // terminal (normally Done) nodes survive restart for the operator to decide.
    let now = epoch_secs();
    let mut cancelled = std::collections::HashSet::new();
    for action in &mut snap.pending_actions {
        if !action.is_pending() {
            continue;
        }
        let requester_stale = snap
            .nodes
            .get(&action.requested_by)
            .is_none_or(|n| n.status == crate::state::TaskStatus::Stale);
        if requester_stale {
            action.status = crate::state::PendingActionStatus::Cancelled;
            action.resolved_at = Some(now);
            action.resolution = Some("requester interrupted by restart".to_string());
            cancelled.insert(action.id.clone());
        }
    }
    // A cancelled iteration leaves its recorded verdict in place as evidence;
    // drop the pointer so nothing reads the closed action as still open.
    for node in snap.nodes.values_mut() {
        if let Some(verdict) = node.review_verdict.as_mut() {
            if verdict
                .pending_action_id
                .as_ref()
                .is_some_and(|id| cancelled.contains(id))
            {
                verdict.pending_action_id = None;
            }
        }
    }
    snap.recompute_status();
    if interrupted {
        snap.updated_at = recovered_at;
        if let Err(e) = write_state_snapshot(&dir.join("state.json"), &snap).await {
            eprintln!("warning: persisting recovered run '{}': {e}", snap.run_id);
        }
    }

    let sessions_dir = dir.join("sessions");
    let manifest_inputs = manifest_run_inputs(dir, &snap.run_id);
    let tracked = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &manifest_inputs,
        dir.to_owned(),
        sessions_dir,
    )
    .with_context(|| format!("reinitialising run '{}'", snap.run_id))?
    .with_external_shutdown()
    .with_control(state.run_control());

    tracked.restore_transcript_chats(&mut snap);
    let emitter = Emitter::new(snap);
    let id = emitter.snapshot().run_id.clone();
    let persister = spawn_persister(emitter.subscribe(), dir.to_owned(), ownership);
    runs_guard(&state.runs).insert(
        id.clone(),
        ManagedRun {
            emitter: emitter.clone(),
            tracked,
            persister,
        },
    );

    // Reloaded runs never auto-execute: the human steers or clicks rerun. But a
    // reloaded run can be advanced by retrying interrupted nodes on demand.
    Ok(id)
}

/// Scan `runs_root` for `<id>/state.json` and reload each. A directory whose
/// flow file vanished (or whose JSON is corrupt) is reported and skipped.
pub async fn load_existing_runs(
    state: std::sync::Arc<AppState>,
    runs_root: &Path,
) -> anyhow::Result<Vec<String>> {
    let mut loaded = Vec::new();
    let mut entries = match tokio::fs::read_dir(runs_root).await {
        Ok(e) => e,
        Err(_) => return Ok(loaded),
    };
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path.is_dir() && path.join("state.json").is_file() {
            match load_run(state.clone(), &path).await {
                Ok(id) => loaded.push(id),
                Err(e) => eprintln!("skipping run {}: {e:#}", path.display()),
            }
        }
    }
    Ok(loaded)
}

// --------------------------------------------------------------------------
// Error / util plumbing
// --------------------------------------------------------------------------
