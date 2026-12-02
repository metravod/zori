use super::*;

/// The console: native ES modules with no build step, embedded so the binary
/// has no runtime asset dir. `ZORI_WEB_DIR` serves them from disk instead
/// (front-end development without a rebuild).
const INDEX_HTML: &str = include_str!("../../web/index.html");
const WEB_FILES: &[(&str, &str)] = &[
    ("app.js", include_str!("../../web/app.js")),
    ("canvas.js", include_str!("../../web/canvas.js")),
    ("graph.js", include_str!("../../web/graph.js")),
    ("icons.js", include_str!("../../web/icons.js")),
    ("md.js", include_str!("../../web/md.js")),
    ("panels.js", include_str!("../../web/panels.js")),
    ("store.js", include_str!("../../web/store.js")),
    ("styles.css", include_str!("../../web/styles.css")),
    (
        "vendor/preact-htm.js",
        include_str!("../../web/vendor/preact-htm.js"),
    ),
];

/// Bind a console server and serve it. `initial_flow`, when given, is booted as
/// the first run so the browser has something to show immediately. Prints the
/// URL (and the first run id) to stdout. `flows_root` is the directory the
/// flow builder saves its YAML to (created if missing).
pub async fn start(
    bind: SocketAddr,
    runs_root: PathBuf,
    flows_root: PathBuf,
    initial_flow: Option<PathBuf>,
    initial_inputs: Vec<(String, String)>,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(&runs_root)
        .with_context(|| format!("creating runs root {}", runs_root.display()))?;
    std::fs::create_dir_all(&flows_root)
        .with_context(|| format!("creating flows root {}", flows_root.display()))?;

    let state = std::sync::Arc::new(AppState {
        runs: Mutex::new(HashMap::new()),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: runs_root.clone(),
        flows_root: flows_root.clone(),
        models_cache: Mutex::new(HashMap::new()),
        allowed_hosts: AllowedHosts::for_bind(bind),
    });

    // Reload any runs left on disk by a previous server (reopen-across-restart):
    // their transcripts and session handles come back; children that were still
    // running come back `Stale` for the human to re-run.
    match load_existing_runs(state.clone(), &runs_root).await {
        Ok(ids) if !ids.is_empty() => {
            println!("reloaded {} prior run(s): {}", ids.len(), ids.join(", "))
        }
        Ok(_) => {}
        Err(e) => eprintln!("warning: could not scan for prior runs: {e:#}"),
    }

    if let Some(path) = &initial_flow {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading flow {}", path.display()))?;
        match boot_flow(
            state.clone(),
            &text,
            Some(path.clone()),
            initial_inputs,
            None,
        )
        .await
        {
            Ok(id) => println!("booted run '{id}' from {}", path.display()),
            Err(e) => eprintln!("warning: could not boot initial flow: {e:#}"),
        }
    }

    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind(bind).await?;
    println!(
        "zori ui on http://{bind}  (runs under {})",
        runs_root.display()
    );
    let shutdown_code = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let signal_state = state.clone();
    let signal_code = shutdown_code.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal(signal_state, signal_code).await;
        })
        .await?;
    settle_shutdown(&state).await;
    // Preserve the conventional shell exit statuses (130/129/143), but only
    // after children are killed, retries are blocked, and state is flushed.
    let code = shutdown_code.load(std::sync::atomic::Ordering::SeqCst);
    if code != 0 {
        std::process::exit(code as i32);
    }
    Ok(())
}

fn build_router(state: std::sync::Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/web/*file", get(web_file))
        .route("/api/settings", get(settings::get).patch(settings::patch))
        .route("/api/chats", post(start_chat))
        .route("/api/runs", get(list_runs).post(boot))
        .route("/api/runs/:id", get(get_run))
        .route("/api/runs/:id/events", get(events))
        .route("/api/runs/:id/transcript/:node", get(transcript))
        .route("/api/runs/:id/steer", post(steer))
        .route("/api/runs/:id/answer", post(answer))
        .route("/api/runs/:id/rerun", post(rerun))
        .route("/api/runs/:id/rerun-stale", post(rerun_stale))
        .route("/api/runs/:id/stop", post(stop))
        .route("/api/runs/:id/patch", post(patch_graph))
        .route("/api/runs/:id/flow", get(run_flow))
        .route("/api/runs/:id/run-proposal", post(run_proposal))
        .route("/api/runs/:id/reject-proposal", post(reject_proposal))
        .route("/api/catalog", get(planner_catalog))
        .route("/api/skills", get(list_skills))
        .route("/api/fleet", get(get_fleet).put(put_fleet))
        .route("/api/harnesses", get(harnesses))
        .route("/api/harnesses/:id/models", get(harness_models))
        .route("/api/flows", get(list_flows))
        .route("/api/flows/open", get(open_flow))
        .route("/api/flows/validate", post(validate_flow))
        .route("/api/flows/save", post(save_flow))
        .route("/api/flows/boot", post(boot_spec))
        .with_state(state.clone())
        // Review F10: the console has no auth and binds loopback by default,
        // so the Host/Origin boundary check runs on *every* route — inside
        // the router's own state so it can read the allow-set — as the outer
        // layer, before any handler sees the request.
        .layer(axum::middleware::from_fn_with_state(state, boundary_guard))
}

// --------------------------------------------------------------------------
// Handlers
// --------------------------------------------------------------------------

async fn index() -> impl IntoResponse {
    let body = dev_file("index.html").unwrap_or_else(|| INDEX_HTML.to_string());
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
}

fn dev_file(name: &str) -> Option<String> {
    let dir = std::env::var_os("ZORI_WEB_DIR")?;
    std::fs::read_to_string(std::path::Path::new(&dir).join(name)).ok()
}

async fn web_file(AxPath(file): AxPath<String>) -> axum::response::Response {
    let Some((name, embedded)) = WEB_FILES.iter().find(|(name, _)| *name == file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = dev_file(&file).unwrap_or_else(|| embedded.to_string());
    let kind = if name.ends_with(".css") {
        "text/css; charset=utf-8"
    } else {
        "text/javascript; charset=utf-8"
    };
    (
        [
            (axum::http::header::CONTENT_TYPE, kind),
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn shutdown_signal(
    state: std::sync::Arc<AppState>,
    code: std::sync::Arc<std::sync::atomic::AtomicU64>,
) {
    let (sig, exit_code) = wait_for_shutdown().await;
    println!("\nshutting down ({sig})");
    code.store(exit_code, std::sync::atomic::Ordering::SeqCst);
    // Close SSE clients first, then interrupt every managed run through its
    // own stop machinery. No child group is killed directly here: the attempt
    // that owns the group kills it and records the interrupted verdict.
    state.shutdown.fire();
    let tracked: Vec<TrackedRun> = runs_guard(&state.runs)
        .values()
        .map(|m| m.tracked.clone())
        .collect();
    for run in tracked {
        run.shutdown();
    }
}

#[cfg(unix)]
async fn wait_for_shutdown() -> (&'static str, u64) {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).ok();
    let mut hup = signal(SignalKind::hangup()).ok();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => ("SIGINT", 130),
        _ = async { if let Some(s) = &mut term { s.recv().await; } else { std::future::pending().await } } => ("SIGTERM", 143),
        _ = async { if let Some(s) = &mut hup { s.recv().await; } else { std::future::pending().await } } => ("SIGHUP", 129),
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown() -> (&'static str, u64) {
    let _ = tokio::signal::ctrl_c().await;
    ("SIGINT", 130)
}

/// Give the interrupted workers a bounded window to kill their child groups
/// and settle, then persist the newest snapshot of every run. A pathological
/// worker cannot keep the server alive forever: after the deadline every
/// still-nonterminal node is settled as interrupted so the reload path never
/// sees a zombie `Running`/`Waiting`/`Pending` status from a graceful stop.
async fn settle_shutdown(state: &std::sync::Arc<AppState>) {
    let runs: Vec<(Emitter, PersisterHandle)> = runs_guard(&state.runs)
        .values()
        .map(|m| (m.emitter.clone(), m.persister.clone()))
        .collect();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
    let mut forced = false;
    loop {
        let settled = runs.iter().all(|(emitter, _)| {
            emitter
                .snapshot()
                .nodes
                .values()
                .all(|n| n.status.is_terminal())
        });
        if settled {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            forced = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    if forced {
        eprintln!("warning: shutdown settle timed out; marking interrupted nodes stopped");
        let now = epoch_secs();
        for (emitter, _) in &runs {
            emitter.mutate(|st| {
                for n in st.nodes.values_mut() {
                    if n.status.is_terminal() {
                        continue;
                    }
                    n.status = TaskStatus::Stopped;
                    n.ask = None;
                    for q in &mut n.questions {
                        q.closed = true;
                    }
                    if n.stderr.trim().is_empty() {
                        n.stderr = "interrupted by zori shutdown".into();
                    }
                    n.finished_at = Some(now);
                }
            });
        }
    }
    for (emitter, persister) in runs {
        // The terminal mutation is already in the persister's broadcast queue.
        // Flush synchronously (bounded) so process exit cannot race state.json.
        let _ = emitter;
        if !tokio::time::timeout(std::time::Duration::from_secs(3), persister.flush())
            .await
            .unwrap_or(false)
        {
            eprintln!("warning: shutdown persistence flush timed out");
        }
    }
}
