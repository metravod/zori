use super::control::{list_messages, send_message};
use super::*;

/// The console: native ES modules with no build step, embedded so the binary
/// has no runtime asset dir. `ZORI_WEB_DIR` serves them from disk instead
/// (front-end development without a rebuild).
const INDEX_HTML: &str = include_str!("../../web/index.html");
const WEB_FILES: &[(&str, &str)] = &[
    ("app.js", include_str!("../../web/app.js")),
    ("auth.js", include_str!("../../web/auth.js")),
    ("canvas.js", include_str!("../../web/canvas.js")),
    ("compare.js", include_str!("../../web/compare.js")),
    ("crew.js", include_str!("../../web/crew.js")),
    ("derby.js", include_str!("../../web/derby.js")),
    ("desktop.js", include_str!("../../web/desktop.js")),
    ("failover.js", include_str!("../../web/failover.js")),
    ("graph.js", include_str!("../../web/graph.js")),
    ("husky.js", include_str!("../../web/husky.js")),
    ("icons.js", include_str!("../../web/icons.js")),
    ("md.js", include_str!("../../web/md.js")),
    (
        "node-transcript.js",
        include_str!("../../web/node-transcript.js"),
    ),
    ("panels.js", include_str!("../../web/panels.js")),
    ("phone.js", include_str!("../../web/phone.js")),
    ("store.js", include_str!("../../web/store.js")),
    ("styles.css", include_str!("../../web/styles.css")),
    ("version.js", include_str!("../../web/version.js")),
    ("zymi.js", include_str!("../../web/zymi.js")),
    (
        "vendor/preact-htm.js",
        include_str!("../../web/vendor/preact-htm.js"),
    ),
];
const WEB_ASSETS: &[(&str, &[u8])] = &[
    (
        "manifest.webmanifest",
        include_bytes!("../../web/manifest.webmanifest"),
    ),
    (
        "brand/apple-touch-icon.png",
        include_bytes!("../../web/brand/apple-touch-icon.png"),
    ),
    (
        "brand/favicon-16.png",
        include_bytes!("../../web/brand/favicon-16.png"),
    ),
    (
        "brand/favicon-32.png",
        include_bytes!("../../web/brand/favicon-32.png"),
    ),
    (
        "brand/favicon-48.png",
        include_bytes!("../../web/brand/favicon-48.png"),
    ),
    (
        "brand/favicon.ico",
        include_bytes!("../../web/brand/favicon.ico"),
    ),
    (
        "brand/icon-192.png",
        include_bytes!("../../web/brand/icon-192.png"),
    ),
    (
        "brand/icon-512.png",
        include_bytes!("../../web/brand/icon-512.png"),
    ),
    (
        "brand/maskable-512.png",
        include_bytes!("../../web/brand/maskable-512.png"),
    ),
    (
        "brand/planner-aurora.webp",
        include_bytes!("../../web/brand/planner-aurora.webp"),
    ),
    (
        "brand/planner.svg",
        include_bytes!("../../web/brand/planner.svg"),
    ),
    (
        "brand/zori-emblem.webp",
        include_bytes!("../../web/brand/zori-emblem.webp"),
    ),
    (
        "brand/zymi.webp",
        include_bytes!("../../web/brand/zymi.webp"),
    ),
    (
        "brand/zori-word.woff2",
        include_bytes!("../../web/brand/zori-word.woff2"),
    ),
];

/// Options for [`start`], parsed from `zori ui` flags and environment.
pub struct UiOptions {
    pub bind: SocketAddr,
    pub runs_root: PathBuf,
    pub flows_root: PathBuf,
    pub initial_flow: Option<PathBuf>,
    pub initial_inputs: Vec<(String, String)>,
    pub public_urls: Vec<crate::auth::PublicUrl>,
    pub trust_proxy: bool,
    pub no_auth: bool,
    pub allow_insecure_http: bool,
}

/// Bind a console server and serve it. `initial_flow`, when given, is booted as
/// the first run so the browser has something to show immediately. Prints the
/// URL (and the first run id) to stdout. `flows_root` is the directory the
/// flow builder saves its YAML to (created if missing).
pub async fn start(opts: UiOptions) -> anyhow::Result<()> {
    let UiOptions {
        bind,
        runs_root,
        flows_root,
        initial_flow,
        initial_inputs,
        public_urls,
        trust_proxy,
        no_auth,
        allow_insecure_http,
    } = opts;

    let any_https_public = public_urls.iter().any(crate::auth::PublicUrl::is_https);
    let auth = if no_auth {
        eprintln!("warning: authentication explicitly disabled via --no-auth");
        crate::auth::RuntimeAuth::disabled()
    } else {
        let env = crate::auth::AuthEnv::from_process();
        crate::auth::RuntimeAuth::load(
            &crate::auth::store_path(),
            &env,
            any_https_public,
            trust_proxy,
        )?
    };
    validate_exposure_policy(
        bind,
        &public_urls,
        auth.is_enabled(),
        no_auth,
        allow_insecure_http,
    )?;

    if allow_insecure_http && auth.is_enabled() && !bind.ip().is_loopback() {
        eprintln!(
            "warning: serving authenticated console over plain HTTP on {bind} (--allow-insecure-http); ensure transport encryption (e.g. Tailscale/WireGuard)"
        );
    }
    for url in &public_urls {
        if !url.is_https() && !matches!(url.host(), "localhost" | "127.0.0.1" | "::1") {
            eprintln!(
                "warning: --public-url {} uses plain http:// (--allow-insecure-http); terminate HTTPS before exposing over untrusted networks",
                url.origin()
            );
        }
    }

    std::fs::create_dir_all(&runs_root)
        .with_context(|| format!("creating runs root {}", runs_root.display()))?;
    std::fs::create_dir_all(&flows_root)
        .with_context(|| format!("creating flows root {}", flows_root.display()))?;

    // Bind before constructing AppState or booting runs so we know the exact
    // socket address (including ephemeral port 0) for local agent callbacks
    // and `.zori-control.json`. A port conflict must never leave an initial
    // flow running without its console.
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let actual_bind = listener.local_addr().unwrap_or(bind);
    let local_endpoint = crate::control::local_endpoint_for(actual_bind);

    let auth_enabled = auth.is_enabled();
    let control_guard =
        crate::control::ControlFileGuard::write(&runs_root, local_endpoint.clone(), auth_enabled)
            .with_context(|| format!("writing control metadata under {}", runs_root.display()))?;

    let state = std::sync::Arc::new(AppState {
        runs: Mutex::new(HashMap::new()),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: runs_root.clone(),
        flows_root: flows_root.clone(),
        models_cache: Mutex::new(HashMap::new()),
        allowed_hosts: AllowedHosts::for_bind_and_public(actual_bind, &public_urls),
        auth,
        agent_tokens: crate::control::AgentTokenStore::new(),
        local_endpoint,
        update: Default::default(),
    });

    let signal = crate::runner::shutdown_signal()?;

    // Recovery and reading the initial flow may block on storage. Poll the
    // signal during startup too, before admitting the initial driver.
    tokio::pin!(signal);
    tokio::select! {
        biased;
        code = &mut signal => {
            interrupt_runs(&state);
            settle_shutdown(&state).await;
            drop(control_guard);
            std::process::exit(code);
        }
        ready = load_console_runs(&state, initial_flow, initial_inputs) => ready?,
    }

    let app = build_router(state.clone());
    let auth_label = if auth_enabled {
        "auth: on"
    } else {
        "auth: off"
    };
    println!(
        "zori ui on http://{actual_bind}  ({auth_label}, runs under {})",
        runs_root.display()
    );
    for url in &public_urls {
        println!("public url: {}", url.origin());
    }
    use std::future::IntoFuture;
    let stop = state.shutdown.clone();
    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { stop.fired().await })
    .into_future();
    tokio::pin!(server);
    let mut stopped = false;
    let code = tokio::select! {
        sig = signal => Some(sig),
        // The console stopped itself: an update asked for a restart.
        result = &mut server => {
            result?;
            stopped = true;
            None
        }
    };
    interrupt_runs(&state);
    // A stalled HTTP connection must not hold the supervisor alive. A server
    // that already stopped is not polled again: it is done.
    if !stopped
        && tokio::time::timeout(std::time::Duration::from_secs(3), server)
            .await
            .is_err()
    {
        eprintln!("warning: timed out draining console connections");
    }
    settle_shutdown(&state).await;
    drop(control_guard);
    // An update that swapped the binary starts the new one here instead of
    // letting the console end — unless the operator interrupted the drain.
    if code.is_none() {
        restart_if_requested(&state);
    }
    std::process::exit(code.unwrap_or(0));
}

async fn load_console_runs(
    state: &std::sync::Arc<AppState>,
    initial_flow: Option<PathBuf>,
    initial_inputs: Vec<(String, String)>,
) -> anyhow::Result<()> {
    // Reload any runs left on disk by a previous server (reopen-across-restart):
    // their transcripts and session handles come back; children that were still
    // running come back `Stale` for the human to re-run.
    match load_existing_runs(state.clone(), &state.runs_root).await {
        Ok(ids) if !ids.is_empty() => {
            println!("reloaded {} prior run(s): {}", ids.len(), ids.join(", "))
        }
        Ok(_) => {}
        Err(e) => eprintln!("warning: could not scan for prior runs: {e:#}"),
    }

    if let Some(path) = &initial_flow {
        let text = tokio::fs::read_to_string(path)
            .await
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
    Ok(())
}

pub(super) fn build_router(state: std::sync::Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/favicon.ico", get(favicon_ico))
        .route("/manifest.webmanifest", get(manifest_webmanifest))
        .route("/web/*file", get(web_file))
        .route("/api/auth/status", get(auth_status))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/agent/whoami", get(agent_whoami))
        .route("/api/settings", get(settings::get).patch(settings::patch))
        .route("/api/version", get(version_get))
        .route("/api/update", post(version_post))
        .route("/api/chats", post(start_chat))
        .route("/api/crews", post(super::crew::create_crew))
        .route("/api/runs", get(list_runs).post(boot))
        .route("/api/runs/:id", get(get_run))
        .route("/api/runs/:id/crew/state", get(super::crew::crew_state))
        .route(
            "/api/runs/:id/crew/messages",
            get(super::crew::crew_messages).post(super::crew::crew_send_message),
        )
        .route("/api/runs/:id/crew/say", post(super::crew::crew_say))
        .route(
            "/api/runs/:id/crew/publish",
            post(super::crew::crew_publish).layer(axum::extract::DefaultBodyLimit::max(
                crate::crew::scheduler::MAX_CREW_ARTIFACT_BYTES + 4096,
            )),
        )
        .route(
            "/api/runs/:id/crew/invocations",
            get(super::crew::crew_invocations),
        )
        .route(
            "/api/runs/:id/crew/artifacts",
            get(super::crew::crew_artifacts),
        )
        .route(
            "/api/runs/:id/crew/artifacts/:artifact_id",
            get(super::crew::crew_artifact_content),
        )
        .route("/api/runs/:id/crew/pause", post(super::crew::crew_pause))
        .route("/api/runs/:id/crew/save", post(super::crew::crew_save_team))
        .route("/api/runs/:id/crew/trunk", get(super::crew::crew_trunk))
        .route(
            "/api/runs/:id/crew/workspace",
            get(super::crew::crew_workspace).post(super::crew::crew_set_workspace),
        )
        .route(
            "/api/runs/:id/crew/conflicts/:member/retry",
            post(super::crew::crew_retry_integration),
        )
        .route(
            "/api/runs/:id/crew/conflicts/:member/discard",
            post(super::crew::crew_discard_integration),
        )
        .route("/api/runs/:id/crew/land", post(super::crew::crew_land))
        .route(
            "/api/runs/:id/crew/invocations/:inv_id/stop",
            post(super::crew::crew_stop_invocation),
        )
        .route(
            "/api/runs/:id/crew/invocations/:inv_id/retry",
            post(super::crew::crew_retry_invocation),
        )
        .route(
            "/api/runs/:id/crew/chains/:chain_id/stop",
            post(super::crew::crew_stop_chain),
        )
        .route(
            "/api/runs/:id/crew/members/:member/reset-session",
            post(super::crew::crew_reset_session),
        )
        .route("/api/runs/:id/events", get(events))
        .route("/api/runs/:id/ui-events", get(ui_events))
        .route("/api/runs/:id/ui-state", get(ui_state))
        .route("/api/runs/:id/nodes/:node/details", get(node_details))
        .route("/api/runs/:id/nodes/:node/artifacts", get(node_artifacts))
        .route(
            "/api/runs/:id/nodes/:node/artifact",
            get(node_artifact_file),
        )
        .route("/api/runs/:id/transcript/:node", get(transcript))
        .route("/api/runs/:id/compare/:node", get(get_compare))
        .route("/api/runs/:id/derby/:node", get(get_derby))
        .route("/api/runs/:id/steer", post(steer))
        .route("/api/runs/:id/answer", post(answer))
        .route("/api/runs/:id/rerun", post(rerun))
        .route("/api/runs/:id/update-node", post(update_node))
        .route("/api/runs/:id/unblock", post(unblock_node))
        .route("/api/runs/:id/rerun-stale", post(rerun_stale))
        .route("/api/runs/:id/stop", post(stop))
        .route("/api/runs/:id/patch", post(patch_graph))
        .route("/api/runs/:id/spawn", post(spawn_node))
        .route("/api/runs/:id/verdict", post(submit_verdict))
        .route(
            "/api/runs/:id/messages",
            get(list_messages).post(send_message),
        )
        .route("/api/runs/:id/actions", get(list_actions))
        .route(
            "/api/runs/:id/actions/:action_id/approve",
            post(approve_action),
        )
        .route(
            "/api/runs/:id/actions/:action_id/reject",
            post(reject_action),
        )
        .route("/api/runs/:id/flow", get(run_flow))
        .route("/api/runs/:id/team-context/:node", get(team_context))
        .route("/api/runs/:id/run-proposal", post(run_proposal))
        .route("/api/runs/:id/place-proposal", post(place_proposal))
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
        // Auth layer runs inside `boundary_guard`: when configured, every
        // `/api/*` endpoint (except `/api/auth/{status,login,logout}`) requires
        // a valid session cookie or Bearer token.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_guard,
        ))
        // Review F10: Host/Origin/Sec-Fetch-Site boundary check and security
        // headers run on *every* route as the outer layer.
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

fn dev_bytes(name: &str) -> Option<Vec<u8>> {
    let dir = std::env::var_os("ZORI_WEB_DIR")?;
    std::fs::read(std::path::Path::new(&dir).join(name)).ok()
}

fn web_content_type(name: &str) -> &'static str {
    if name.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if name.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if name.ends_with(".webmanifest") {
        "application/manifest+json; charset=utf-8"
    } else if name.ends_with(".svg") {
        "image/svg+xml"
    } else if name.ends_with(".webp") {
        "image/webp"
    } else if name.ends_with(".png") {
        "image/png"
    } else if name.ends_with(".ico") {
        "image/x-icon"
    } else if name.ends_with(".woff2") {
        "font/woff2"
    } else {
        "text/javascript; charset=utf-8"
    }
}

fn serve_web_asset(file: &str) -> axum::response::Response {
    if let Some((name, embedded)) = WEB_FILES.iter().find(|(name, _)| *name == file) {
        let body = dev_file(name).unwrap_or_else(|| (*embedded).to_string());
        return (
            [
                (axum::http::header::CONTENT_TYPE, web_content_type(name)),
                (axum::http::header::CACHE_CONTROL, "no-cache"),
            ],
            body,
        )
            .into_response();
    }
    if let Some((name, embedded)) = WEB_ASSETS.iter().find(|(name, _)| *name == file) {
        let body = dev_bytes(name).unwrap_or_else(|| embedded.to_vec());
        return (
            [
                (axum::http::header::CONTENT_TYPE, web_content_type(name)),
                (axum::http::header::CACHE_CONTROL, "no-cache"),
            ],
            body,
        )
            .into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

async fn favicon_ico() -> axum::response::Response {
    serve_web_asset("brand/favicon.ico")
}

async fn manifest_webmanifest() -> axum::response::Response {
    serve_web_asset("manifest.webmanifest")
}

async fn web_file(AxPath(file): AxPath<String>) -> axum::response::Response {
    serve_web_asset(&file)
}

pub(super) fn interrupt_runs(state: &AppState) {
    state.shutdown.fire();
    let tracked: Vec<TrackedRun> = runs_guard(&state.runs)
        .values()
        .map(|m| m.tracked.clone())
        .collect();
    for run in tracked {
        run.shutdown();
    }
}

/// Give the interrupted workers a bounded window to kill their child groups
/// and settle, then persist the newest snapshot of every run. A pathological
/// worker cannot keep the server alive forever: after the deadline every
/// still-nonterminal node is settled as interrupted so the reload path never
/// sees a zombie `Running`/`Waiting`/`Pending` status from a graceful stop.
pub(super) async fn settle_shutdown(state: &std::sync::Arc<AppState>) {
    // Shutdown owns the registry: once the HTTP boundary is closed no lookup
    // may resurrect a clone, and dropping these last emitters is what lets the
    // persistence writers close their broadcast receivers and release the
    // run-directory ownership locks before a supervisor immediately restarts.
    let runs: Vec<(Emitter, PersisterHandle)> = {
        let mut guard = runs_guard(&state.runs);
        guard
            .drain()
            .map(|(_, m)| (m.emitter, m.persister))
            .collect()
    };
    // A node can transiently publish a terminal verdict between attempts.
    // Wait for the workers themselves (including their final manifest writes).
    if tokio::time::timeout(std::time::Duration::from_secs(25), state.drivers.closed())
        .await
        .is_err()
    {
        eprintln!("warning: shutdown settle timed out");
    }
    let now = epoch_secs();
    for (emitter, _) in &runs {
        if emitter.read(|st| st.kind == crate::state::RunKind::Crew) {
            crate::crew::scheduler::settle_crew_shutdown(emitter, now);
            continue;
        }
        super::control::cancel_pending_actions(emitter, "run interrupted by shutdown");
        let interrupted: Vec<String> = emitter.read(|st| {
            st.nodes
                .values()
                .filter(|n| !n.status.is_terminal())
                .map(|n| n.id.clone())
                .collect()
        });
        for id in interrupted {
            let changed = emitter.mutate_node_detail_if_changed(&id, |n| {
                if n.status.is_terminal() {
                    return false;
                }
                n.status = TaskStatus::Stopped;
                n.ask = None;
                for q in &mut n.questions {
                    q.closed = true;
                }
                n.replace_stderr(format!("interrupted by zori shutdown\n{}", n.stderr));
                n.finished_at = Some(now);
                true
            });
            if let Err(e) = changed {
                eprintln!("warning: settling node '{id}' during shutdown: {e}");
            }
        }
    }
    futures_util::future::join_all(runs.into_iter().map(|(emitter, persister)| async move {
        if !tokio::time::timeout(std::time::Duration::from_secs(3), persister.flush())
            .await
            .unwrap_or(false)
        {
            eprintln!("warning: shutdown persistence flush failed or timed out");
        }
        drop(emitter);
        if tokio::time::timeout(std::time::Duration::from_secs(1), persister.finished())
            .await
            .is_err()
        {
            eprintln!("warning: shutdown persistence writer did not release its run lock");
        }
    }))
    .await;
}
