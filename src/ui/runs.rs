use super::*;

#[derive(Serialize)]
pub(super) struct RunSummary {
    chat_title: Option<String>,
    launched_run: Option<String>,
    run_id: String,
    flow_name: String,
    status: String,
    updated_at: u64,
    created_at: u64,
    activity_at: u64,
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
    let mut out: Vec<((u64, u64, u64), RunSummary)> = emitters
        .iter()
        .map(|emitter| {
            emitter.read(|s| {
                (
                    emitter.activity_order_key(s),
                    RunSummary {
                        launched_run: s
                            .nodes
                            .get("chat")
                            .filter(|_| s.is_chat)
                            .and_then(|n| n.proposal.as_ref()?.run_id.clone()),
                        chat_title: s.is_chat.then(|| {
                            s.nodes
                                .get("chat")
                                .and_then(|n| n.first_turn_preview())
                                .map(|text| {
                                    text.trim()
                                        .chars()
                                        .take(48)
                                        .map(|c| if c.is_whitespace() { ' ' } else { c })
                                        .collect()
                                })
                                .unwrap_or_default()
                        }),
                        run_id: s.run_id.clone(),
                        flow_name: s.flow_name.clone(),
                        status: format!("{:?}", s.status).to_lowercase(),
                        updated_at: s.updated_at,
                        created_at: s.created_at,
                        activity_at: emitter.effective_activity_at(s),
                        nodes: s.nodes.len(),
                    },
                )
            })
        })
        .collect();
    out.sort_by(|(key_a, a), (key_b, b)| key_b.cmp(key_a).then_with(|| b.run_id.cmp(&a.run_id)));
    Json(out.into_iter().map(|(_, summary)| summary).collect())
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
    m.emitter
        .try_snapshot()
        .map(Json)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))
}

pub(super) async fn events(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: axum::http::Extensions,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let m = lookup(&state, &id)?;
    let emitter = m.emitter.clone();
    let rx = emitter.subscribe();
    let current = emitter
        .try_snapshot()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let agent_digest = extensions
        .get::<crate::control::AgentTokenDigest>()
        .map(|digest| digest.0);
    let token_store = state.agent_tokens.clone();
    let token_active =
        move || agent_digest.is_none_or(|digest| token_store.is_digest_active(&digest));

    // Fold lightweight revision notices (tokio) into a `futures::Stream`
    // (axum SSE) of legacy full-state frames. Each frame is self-contained;
    // notices queued during serialization are drained so the CLI receives the
    // latest state rather than every intermediate revision. Closed ends the
    // stream. Agent bearer credentials are re-checked while the stream is
    // open: revocation must not leave a pre-revocation connection streaming
    // fresh run data forever.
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
                        Ok(_) => {
                            if !token_active() {
                                break;
                            }
                            // Legacy frames are self-contained too. Drain notices that
                            // arrived while the previous full snapshot was serialized;
                            // the CLI needs the latest full state, not every revision.
                            loop {
                                match rx.try_recv() {
                                    Ok(_) => {}
                                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                                    Err(_) => break,
                                }
                            }
                            let snap = match emitter.try_snapshot() {
                                Ok(snap) => snap,
                                Err(error) => {
                                    eprintln!(
                                        "warning: closing legacy events stream for run '{id}': {error:#}"
                                    );
                                    break;
                                }
                            };
                            yield Ok(snap_event(&snap));
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if !token_active() {
                                break;
                            }
                            let snap = match emitter.try_snapshot() {
                                Ok(snap) => snap,
                                Err(error) => {
                                    eprintln!(
                                        "warning: closing legacy events stream for run '{id}': {error:#}"
                                    );
                                    break;
                                }
                            };
                            yield Ok(snap_event(&snap));
                        }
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

fn compact_event(frame: &str) -> Event {
    // The JSON text is encoded once per run revision and shared as an Arc by
    // every compact subscriber. `data` copies it into this response's SSE
    // framing, but does not re-serialize the state.
    Event::default().event("run").data(frame)
}

/// Compact browser state: one self-contained graph snapshot at open/reconnect,
/// then coalesced revisions (at most four progress frames per second).
pub(super) async fn ui_events(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
    extensions: axum::http::Extensions,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let m = lookup(&state, &id)?;
    let emitter = m.emitter.clone();
    // Subscribe before reading the initial frame: a mutation landing between
    // the two cannot be missed. Duplicate delivery of the same revision is
    // harmless because every compact frame is self-contained.
    let rx = emitter.subscribe_compact();
    let current = emitter.compact_frame();
    let agent_digest = extensions
        .get::<crate::control::AgentTokenDigest>()
        .map(|digest| digest.0);
    let token_store = state.agent_tokens.clone();
    let token_active =
        move || agent_digest.is_none_or(|digest| token_store.is_digest_active(&digest));
    let shutdown = state.shutdown.clone();
    let stream = futures_util::StreamExt::map(
        compact_sse_stream(emitter, rx, current, token_active, shutdown),
        |frame| frame.map(|frame| compact_event(&frame)),
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// Frame forwarding loop of one compact browser subscription. Factored out of
/// the handler so tests can drive a receiver they deliberately starved into a
/// lag before the first poll.
pub(crate) fn compact_sse_stream(
    emitter: crate::state::Emitter,
    rx: broadcast::Receiver<std::sync::Arc<str>>,
    current: std::sync::Arc<str>,
    token_active: impl Fn() -> bool + Send + 'static,
    shutdown: crate::runner::StopFlag,
) -> impl Stream<Item = Result<std::sync::Arc<str>, Infallible>> {
    async_stream::stream! {
        if token_active() {
            yield Ok(current);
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
                        Ok(frame) => {
                            if !token_active() {
                                break;
                            }
                            yield Ok(frame);
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if !token_active() {
                                break;
                            }
                            // Frames are compact snapshots, not deltas. A slow
                            // client that missed revisions only needs the
                            // authoritative current one; this also guarantees
                            // that a terminal frame is not lost behind a lag.
                            // Re-subscribe first: the old queue still holds
                            // stale revisions that would otherwise be delivered
                            // after the fresh snapshot (rev 34 followed by 19),
                            // and subscribing before the read cannot skip a
                            // newer frame — duplicates are harmless because
                            // every frame is self-contained.
                            rx = emitter.subscribe_compact();
                            let frame = emitter.compact_frame();
                            yield Ok(frame);
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    }
}

/// One-shot compact state for compatibility checks and tests. The browser
/// normally uses the initial `ui-events` frame instead of a separate GET.
pub(super) async fn ui_state(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath(id): AxPath<String>,
) -> Result<axum::response::Response, ApiError> {
    let m = lookup(&state, &id)?;
    let frame = m.emitter.compact_frame();
    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        frame.to_string(),
    )
        .into_response())
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct NodeDetailsQuery {
    /// Number of transcript turns the client already holds.
    turns: Option<usize>,
    /// UTF-8 byte length held in the last of those turns.
    tail: Option<usize>,
    /// UTF-8 byte offset already held in output/stderr.
    output: Option<usize>,
    stderr: Option<usize>,
    /// Detail reset epoch from the compact frame/previous detail response.
    epoch: Option<u64>,
}

fn suffix_from(text: &str, offset: usize) -> Option<&str> {
    if offset > text.len() {
        return None;
    }
    text.get(offset..)
}

#[derive(Clone)]
struct LazyDetailVersions {
    detail: serde_json::Value,
    transcript: serde_json::Value,
    output: serde_json::Value,
    stderr: serde_json::Value,
}

struct NodeDetailHead<'a> {
    harness: &'a str,
    model: &'a Option<String>,
    status: crate::state::TaskStatus,
    session: &'a Option<crate::state::SessionRef>,
    proposal: &'a Option<crate::state::FlowProposal>,
    detail_epoch: u64,
}

#[allow(clippy::too_many_arguments)]
fn build_node_details_response(
    node: &str,
    head: NodeDetailHead<'_>,
    rev: u64,
    instance: u64,
    versions: LazyDetailVersions,
    messages: Vec<crate::state::AgentMessage>,
    query: &NodeDetailsQuery,
    turns: &[crate::state::Turn],
    output_text: &str,
    stderr_text: &str,
) -> serde_json::Value {
    let output_offset = query.output.unwrap_or(0);
    let stderr_offset = query.stderr.unwrap_or(0);
    let client_turns = query.turns.unwrap_or(0);
    let client_tail = query.tail.unwrap_or(0);
    let epoch_matches = query.epoch.is_none_or(|epoch| epoch == head.detail_epoch);

    // Omitting the epoch is the explicit full-read form used for the first
    // lazy load. Cursors are only meaningful together with a known epoch.
    let mut reset = query.epoch.is_none() || !epoch_matches;
    let output_suffix = suffix_from(output_text, output_offset);
    let stderr_suffix = suffix_from(stderr_text, stderr_offset);
    if output_suffix.is_none() || stderr_suffix.is_none() {
        reset = true;
    }
    if client_turns > turns.len() {
        reset = true;
    }
    let tail_index = client_turns.checked_sub(1);
    if let Some(idx) = tail_index {
        // A stale cursor must degrade to a reset, never to a panic.
        match turns.get(idx) {
            Some(turn)
                if client_tail <= turn.text.len()
                    && suffix_from(&turn.text, client_tail).is_some() => {}
            _ => reset = true,
        }
    }

    let (turns_out, turns_from, tail_turn, output, output_from, stderr, stderr_from) = if reset {
        (
            turns.to_vec(),
            0,
            serde_json::Value::Null,
            output_text.to_owned(),
            0,
            stderr_text.to_owned(),
            0,
        )
    } else {
        let tail_turn = tail_index.and_then(|idx| {
            let turn = turns.get(idx)?;
            let append = suffix_from(&turn.text, client_tail)?.to_owned();
            (!append.is_empty()).then(|| {
                serde_json::json!({
                    "index": idx,
                    "text_append": append,
                    "len": turn.text.len(),
                })
            })
        });
        (
            turns.get(client_turns..).unwrap_or_default().to_vec(),
            client_turns,
            tail_turn.unwrap_or(serde_json::Value::Null),
            output_suffix.unwrap_or_default().to_owned(),
            output_offset,
            stderr_suffix.unwrap_or_default().to_owned(),
            stderr_offset,
        )
    };
    serde_json::json!({
        "node": node,
        "rev": rev,
        "instance": instance,
        "harness": head.harness,
        "model": head.model,
        "status": head.status,
        "session": head.session,
        "proposal": head.proposal,
        "detail_epoch": head.detail_epoch,
        "detail_version": versions.detail,
        "transcript_version": versions.transcript,
        "output_version": versions.output,
        "stderr_version": versions.stderr,
        "turn_count": turns.len(),
        // Per-turn byte lengths let the client detect an ACP append to an
        // earlier turn (after a human/watchdog entry), which the suffix
        // protocol cannot express: only the client's last turn can grow.
        "turn_lens": turns.iter().map(|t| t.text.len()).collect::<Vec<_>>(),
        "output_len": output_text.len(),
        "stderr_len": stderr_text.len(),
        "reset": reset,
        "turns_from": turns_from,
        "turns": turns_out,
        "tail_turn": tail_turn,
        "output_from": output_from,
        "output": output,
        "stderr_from": stderr_from,
        "stderr": stderr,
        "messages": messages,
    })
}

enum PreparedNodeDetails {
    Inline(serde_json::Value),
    Offloaded {
        shell: Box<crate::state::TaskNode>,
        run_dir: Option<PathBuf>,
        rev: u64,
        versions: LazyDetailVersions,
        messages: Vec<crate::state::AgentMessage>,
    },
}

/// Lazy detail for one selected node. The first response (zero cursors) is the
/// full transcript/output for that node only; later responses carry suffixes
/// after the client's byte cursors. A reset epoch or impossible cursor returns
/// `reset: true` with a fresh full payload. Neighbouring nodes are never cloned.
pub(super) async fn node_details(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, node)): AxPath<(String, String)>,
    Query(query): Query<NodeDetailsQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let instance = m.emitter.stream_instance();
    let prepared = m.emitter.read(|st| {
        let n = st.nodes.get(&node)?;
        let compact = crate::state::compact_node_json(st, n);
        let versions = LazyDetailVersions {
            detail: compact["detail_version"].clone(),
            transcript: compact["transcript_version"].clone(),
            output: compact["output_version"].clone(),
            stderr: compact["stderr_version"].clone(),
        };
        let messages: Vec<_> = st
            .messages
            .iter()
            .filter(|message| message.from == node || message.to == node)
            .cloned()
            .collect();
        if crate::state::detail_is_offloaded(n) {
            // The shell is compact by definition: payloads were evicted and the
            // cloned metadata pins the journal byte boundary for this revision.
            return Some(PreparedNodeDetails::Offloaded {
                shell: Box::new(n.clone()),
                run_dir: st.out_dir.clone(),
                rev: st.rev,
                versions,
                messages,
            });
        }
        let body = build_node_details_response(
            &node,
            NodeDetailHead {
                harness: &n.harness,
                model: &n.model,
                status: n.status,
                session: &n.session,
                proposal: &n.proposal,
                detail_epoch: n.detail_epoch,
            },
            st.rev,
            instance,
            versions,
            messages,
            &query,
            &n.turns,
            &n.output,
            &n.stderr,
        );
        Some(PreparedNodeDetails::Inline(body))
    });
    let Some(prepared) = prepared else {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")));
    };
    let body = match prepared {
        PreparedNodeDetails::Inline(body) => body,
        PreparedNodeDetails::Offloaded {
            shell,
            run_dir,
            rev,
            versions,
            messages,
        } => {
            let detail = if let Some(run_dir) = run_dir {
                crate::state::read_detail_journal_channels(
                    &run_dir,
                    &shell,
                    crate::state::DetailChannels::UI_DETAIL,
                )
                .map_err(|e| {
                    ApiError(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("loading detail journal for '{node}': {e}"),
                    )
                })?
            } else {
                crate::state::NodeDetailSnapshot::default()
            };
            build_node_details_response(
                &node,
                NodeDetailHead {
                    harness: &shell.harness,
                    model: &shell.model,
                    status: shell.status,
                    session: &shell.session,
                    proposal: &shell.proposal,
                    detail_epoch: shell.detail_epoch,
                },
                rev,
                instance,
                versions,
                messages,
                &query,
                &detail.turns,
                &detail.output,
                &detail.stderr,
            )
        }
    };
    Ok(Json(body))
}

pub(super) async fn transcript(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, node)): AxPath<(String, String)>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let m = lookup(&state, &id)?;
    let snap = m
        .emitter
        .try_snapshot_hydrating([node.as_str()])
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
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
    crate::artifacts::lock_run_directory(dir)
}

pub(super) async fn write_state_snapshot(path: &Path, snap: &RunState) -> std::io::Result<()> {
    // `snap` is the authoritative in-memory representation. The on-disk
    // representation deliberately projects journaled detail down to metadata;
    // rewriting state.json then stays proportional to graph/control size even
    // while ACP text streams. Unsynced legacy detail remains inline in this
    // projection as the compatibility/correctness fallback.
    let persisted = crate::state::projected_for_persist(snap);
    let json = serde_json::to_vec_pretty(&persisted)?;
    // write-then-rename so a crash mid-write never truncates a
    // previously-good state.json.
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, &json).await?;
    tokio::fs::rename(tmp, path).await
}

/// Spawn a task that persists coalesced state revisions to `<dir>/state.json`
/// until the channel closes (the run's emitter is dropped). Semantic changes
/// flush immediately; high-frequency progress flushes at most once a second.
/// The returned handle can ask the writer to drain every already-published
/// revision and acknowledge — the shutdown path relies on that instead of
/// racing an asynchronous write.
pub(super) fn spawn_persister(
    emitter: Emitter,
    dir: PathBuf,
    ownership: std::fs::File,
) -> PersisterHandle {
    let (flush_tx, mut flush_rx) =
        tokio::sync::mpsc::unbounded_channel::<tokio::sync::oneshot::Sender<std::io::Result<()>>>();
    let done = std::sync::Arc::new(tokio::sync::Notify::new());
    let done_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let task_done = done.clone();
    let task_done_flag = done_flag.clone();
    // Subscribe synchronously before spawning the writer. Execution can start
    // immediately after this constructor returns; creating the receiver inside
    // the task would reopen exactly the missed-first-transition race the
    // subscription-before-registration ordering is meant to close.
    let state = emitter.state_handle();
    let mut rx = emitter.subscribe();
    drop(emitter);
    tokio::spawn(async move {
        let path = dir.join("state.json");
        let snapshot = || {
            let mut state = state.lock().unwrap();
            crate::state::clone_projected_for_persist(&mut state)
        };
        let mut dirty = false;
        let mut flush_tick = tokio::time::interval(std::time::Duration::from_secs(1));
        flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let ack = tokio::select! {
                biased;
                Some(ack) = flush_rx.recv() => Some(ack),
                _ = flush_tick.tick() => None,
                msg = rx.recv() => {
                    match msg {
                        Ok(change) => {
                            let mut urgent = change.urgent;
                            loop {
                                match rx.try_recv() {
                                    Ok(next) => urgent |= next.urgent,
                                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                                    Err(_) => break,
                                }
                            }
                            dirty = true;
                            if urgent {
                                let snap = snapshot();
                                let result = write_state_snapshot(&path, &snap).await;
                                if let Err(e) = &result {
                                    eprintln!("warning: writing {}: {e}", path.display());
                                } else {
                                    dirty = false;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => dirty = true,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                    continue;
                },
            };
            if ack.is_some() {
                // A flush asks for every mutation published before the request.
                // The flush channel is biased ahead of revision notices, so drain
                // those notices here; otherwise a fast shutdown acknowledge could
                // race ahead of the final terminal mutation and write nothing.
                loop {
                    match rx.try_recv() {
                        Ok(_) => dirty = true,
                        Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
            }
            if dirty {
                let snap = snapshot();
                let result = write_state_snapshot(&path, &snap).await;
                match &result {
                    Ok(()) => dirty = false,
                    Err(e) => eprintln!("warning: writing {}: {e}", path.display()),
                }
                if let Some(ack) = ack {
                    let _ = ack.send(result);
                }
            } else if let Some(ack) = ack {
                let _ = ack.send(Ok(()));
            }
        }
        if dirty {
            let snap = snapshot();
            if let Err(e) = write_state_snapshot(&path, &snap).await {
                eprintln!("warning: writing {}: {e}", path.display());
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
    // `out_dir` inside state.json is provenance, not authority: the console
    // locked THIS directory and all journal IO for the loaded copy must stay
    // underneath it. This is what makes a copied run dir independent from the
    // original absolute path embedded in the old snapshot.
    let opened_dir = crate::artifacts::absolute(dir);
    snap.out_dir = Some(opened_dir.clone());
    for local in ["flow.yml", "chat.yml"] {
        let candidate = opened_dir.join(local);
        if candidate.is_file() {
            snap.flow_path = candidate;
            break;
        }
    }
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
            let hydration_failed = match crate::state::hydrate_node_detail(&opened_dir, n) {
                Ok(_) => false,
                Err(e) => {
                    eprintln!(
                        "warning: hydrating interrupted node '{}' during recovery: {e}",
                        n.id
                    );
                    true
                }
            };
            n.status = TaskStatus::Stale;
            n.ask = None;
            if !hydration_failed {
                let reason = "interrupted by zori shutdown or restart; marked stale on reload";
                n.replace_stderr(if n.stderr.is_empty() {
                    reason.to_owned()
                } else {
                    format!("{reason}\n{}", n.stderr)
                });
                crate::state::mark_detail_unsynced(n);
            }
            // On a read error the compact metadata remains the last trustworthy
            // link to the journal. Do not replace that link with an inline stub
            // containing only this recovery sentence; a later retry can hydrate
            // the original bytes once the journal is readable again.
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
    if interrupted || !cancelled.is_empty() {
        snap.updated_at = now;
        snap.activity_at = Some(now);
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
    let id = emitter.read(|snap| snap.run_id.clone());
    if emitter.detail_migration_dirty() {
        let projected = emitter.persistence_snapshot();
        if let Err(e) = write_state_snapshot(&dir.join("state.json"), &projected).await {
            eprintln!("warning: persisting migrated run '{}': {e}", id);
        }
    }
    let persister = spawn_persister(emitter.clone(), dir.to_owned(), ownership);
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
