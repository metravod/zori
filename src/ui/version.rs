//! The console's own version: `GET /api/version` and `POST /api/update`.
//!
//! The browser asks for the version at boot. The first ask — and every
//! [`CHECK_EVERY`] after it — starts a release check in the background and
//! answers `checking` until it lands. An update runs `zori update`'s download,
//! digest check and atomic swap in the background too, then asks the server
//! to drain exactly as it does on Ctrl-C and `exec`s the new binary in place
//! (see [`restart_if_requested`]): same pid, arguments, environment and port,
//! so the browser only sees the port drop for a moment and reloads.

use super::*;
use std::sync::Arc;

use anyhow::anyhow;

/// How long one release check answers `GET /api/version`.
const CHECK_EVERY: u64 = 10 * 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Phase {
    #[default]
    Idle,
    Checking,
    Downloading,
    Installing,
    /// The binary is swapped: draining now, `exec` next.
    Restarting,
}

#[derive(Default)]
pub(super) struct UpdateState {
    phase: Phase,
    /// The newest release tag GitHub last reported.
    latest: Option<String>,
    /// `latest` is newer than this binary.
    newer: bool,
    /// Whether Homebrew owns the exe; `None` until the first check.
    brew: Option<bool>,
    /// Epoch secs of the last finished check.
    checked_at: Option<u64>,
    /// The tag an update is installing.
    target: Option<String>,
    error: Option<String>,
    /// The exe an update replaced, as resolved before the swap: on Linux
    /// `current_exe()` reads `… (deleted)` afterwards.
    exe: Option<PathBuf>,
}

/// Release state plus the restart a finished update asks for.
#[derive(Default)]
pub(super) struct Updater {
    state: Mutex<UpdateState>,
    restart: crate::runner::StopFlag,
}

impl Updater {
    fn lock(&self) -> std::sync::MutexGuard<'_, UpdateState> {
        state::lock_recovering(&self.state, "update state")
    }
}

/// What `GET /api/version` answers.
#[derive(Serialize, Debug)]
pub(super) struct Version {
    version: &'static str,
    /// The newest release tag GitHub last reported.
    latest: Option<String>,
    /// That release is newer than this binary.
    available: bool,
    /// This install can swap its own binary (Homebrew's cannot).
    can_update: bool,
    phase: Phase,
    /// The tag an update is installing.
    target: Option<String>,
    error: Option<String>,
    /// Epoch secs of the last finished check.
    checked_at: Option<u64>,
}

/// `GET /api/version`: the running version, the latest release seen and
/// what an update is doing. A stale or missing check starts one in the
/// background, so the answer says `checking` until it lands.
pub(super) async fn version_get(State(state): State<Arc<AppState>>) -> Json<Version> {
    check_if_stale(&state, crate::update::check);
    Json(view(&state))
}

/// `POST /api/update`: install the latest release, then restart the console.
/// Returns at once; the stages show up on `GET /api/version`.
pub(super) async fn version_post(
    State(state): State<Arc<AppState>>,
) -> Result<StatusCode, ApiError> {
    if state.update.lock().brew == Some(true) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!(
                "zori is managed by Homebrew: run brew upgrade {}/zori",
                crate::update::TAP
            ),
        ));
    }
    start_update(&state, |progress| {
        let found = crate::update::check()?;
        if !found.newer {
            anyhow::bail!(
                "zori {} is already the latest release ({})",
                env!("CARGO_PKG_VERSION"),
                found.tag
            );
        }
        crate::update::apply(&found.tag, progress)
    })?;
    Ok(StatusCode::ACCEPTED)
}

fn view(state: &AppState) -> Version {
    let u = state.update.lock();
    Version {
        version: env!("CARGO_PKG_VERSION"),
        latest: u.latest.clone(),
        available: u.newer,
        can_update: u.brew == Some(false),
        phase: u.phase,
        target: u.target.clone(),
        error: u.error.clone(),
        checked_at: u.checked_at,
    }
}

/// Start a release check when the last one is stale, unless a check or an
/// update is already running. `ask` does the asking on a worker thread; its
/// answer replaces the latest release seen, or its error is reported while
/// the previous answer stands.
pub(super) fn check_if_stale(
    state: &Arc<AppState>,
    ask: impl FnOnce() -> anyhow::Result<crate::update::Check> + Send + 'static,
) -> bool {
    {
        let mut u = state.update.lock();
        let fresh = u
            .checked_at
            .is_some_and(|at| epoch_secs().saturating_sub(at) < CHECK_EVERY);
        if u.phase != Phase::Idle || fresh {
            return false;
        }
        u.phase = Phase::Checking;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let found = tokio::task::spawn_blocking(ask)
            .await
            .unwrap_or_else(|e| Err(anyhow!("release check task failed: {e}")));
        let mut u = state.update.lock();
        // An update may have started meanwhile; its stage wins.
        if u.phase == Phase::Checking {
            u.phase = Phase::Idle;
        }
        u.checked_at = Some(epoch_secs());
        match found {
            Ok(found) => {
                u.latest = Some(found.tag);
                u.newer = found.newer;
                u.brew = Some(found.brew);
                u.error = None;
            }
            Err(e) => u.error = Some(format!("{e:#}")),
        }
    });
    true
}

/// Start an update in the background and return at once. `job` downloads
/// and swaps the binary on a worker thread, reporting its stages. On success
/// the state reads `restarting`, the restart flag is set and the console
/// drains as on Ctrl-C; a failure returns to idle with the error.
pub(super) fn start_update(
    state: &Arc<AppState>,
    job: impl FnOnce(&mut dyn FnMut(crate::update::Stage)) -> anyhow::Result<crate::update::Installed>
        + Send
        + 'static,
) -> Result<(), ApiError> {
    {
        let mut u = state.update.lock();
        if !matches!(u.phase, Phase::Idle | Phase::Checking) {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "an update is already running".into(),
            ));
        }
        u.phase = Phase::Downloading;
        u.error = None;
    }
    let state = state.clone();
    tokio::spawn(async move {
        let reporting = state.clone();
        let mut progress = move |stage: crate::update::Stage| {
            reporting.update.lock().phase = match stage {
                crate::update::Stage::Downloading { .. } => Phase::Downloading,
                crate::update::Stage::Installing => Phase::Installing,
            };
        };
        let result = tokio::task::spawn_blocking(move || job(&mut progress))
            .await
            .unwrap_or_else(|e| Err(anyhow!("update task failed: {e}")));
        let mut u = state.update.lock();
        match result {
            Ok(installed) => {
                u.exe = Some(installed.exe);
                u.target = Some(installed.tag);
                u.phase = Phase::Restarting;
                drop(u);
                state.update.restart.fire();
                state.shutdown.fire();
            }
            Err(e) => {
                u.phase = Phase::Idle;
                u.error = Some(format!("{e:#}"));
            }
        }
    });
    Ok(())
}

/// After the drain: an update that swapped the binary `exec`s it here, in
/// place of exiting.
pub(super) fn restart_if_requested(state: &AppState) {
    if !state.update.restart.is_fired() {
        return;
    }
    let Some(exe) = state.update.lock().exe.clone() else {
        return;
    };
    exec(&exe);
}

/// Replace this process with the freshly installed binary. `exec` keeps the
/// pid, the arguments, the environment, the working directory and the stdio,
/// so a console started by hand stays the terminal's foreground job and
/// rebinds its port at once.
#[cfg(unix)]
fn exec(exe: &Path) -> ! {
    use std::os::unix::process::CommandExt;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let err = std::process::Command::new(exe).args(&args).exec();
    let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    eprintln!(
        "error: could not restart zori ({}): {err}\nstart it again: {} {}",
        exe.display(),
        exe.display(),
        args.join(" ")
    );
    std::process::exit(1);
}

#[cfg(not(unix))]
fn exec(exe: &Path) -> ! {
    eprintln!("updated {} — start zori again to run it", exe.display());
    std::process::exit(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{Check, Installed, Stage};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn app() -> Arc<AppState> {
        Arc::new(AppState {
            runs: Mutex::new(HashMap::new()),
            drivers: Default::default(),
            shutdown: crate::runner::StopFlag::default(),
            runs_root: std::env::temp_dir(),
            flows_root: std::env::temp_dir(),
            models_cache: Mutex::new(HashMap::new()),
            allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
            auth: Default::default(),
            agent_tokens: Default::default(),
            local_endpoint: String::new(),
            update: Default::default(),
        })
    }

    fn release(tag: &str, newer: bool) -> anyhow::Result<Check> {
        Ok(Check {
            tag: tag.to_owned(),
            newer,
            brew: false,
        })
    }

    async fn until(state: &AppState, done: impl Fn(&Updater) -> bool) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !done(&state.update) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the background task settles");
    }

    async fn idle(state: &AppState) {
        until(state, |u| u.lock().phase == Phase::Idle).await;
    }

    #[tokio::test]
    async fn the_first_get_checks_in_the_background_and_the_answer_follows() {
        let state = app();
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        assert!(check_if_stale(&state, move || {
            seen.fetch_add(1, Ordering::SeqCst);
            release("v9.9.9", true)
        }));
        // Unknown yet: the version is there, the release is not.
        let v = view(&state);
        assert_eq!(v.phase, Phase::Checking);
        assert_eq!((v.latest, v.available, v.can_update), (None, false, false));
        idle(&state).await;
        let v = view(&state);
        assert_eq!(
            (v.latest.as_deref(), v.available, v.can_update),
            (Some("v9.9.9"), true, true)
        );
        assert_eq!(v.phase, Phase::Idle);
        assert!(v.checked_at.is_some());

        // Fresh: the next get answers from the last check and asks nothing.
        assert!(!check_if_stale(&state, || panic!(
            "a fresh check must not ask GitHub"
        )));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let v = serde_json::to_value(view(&state)).unwrap();
        assert_eq!(v["phase"], "idle");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["can_update"], true);
    }

    #[tokio::test]
    async fn a_stale_check_runs_again_and_a_failed_one_keeps_the_last_answer() {
        let state = app();
        check_if_stale(&state, || release("v9.9.9", true));
        idle(&state).await;
        state.update.lock().checked_at = Some(0);
        check_if_stale(&state, || anyhow::bail!("github is down"));
        assert_eq!(view(&state).phase, Phase::Checking);
        assert!(
            view(&state).available,
            "the previous answer stands while checking"
        );
        idle(&state).await;
        let v = view(&state);
        assert_eq!((v.latest.as_deref(), v.available), (Some("v9.9.9"), true));
        assert!(
            v.error.as_deref().unwrap().contains("github is down"),
            "{}",
            v.error.unwrap()
        );
        // The failed check counts as a check: no tight retry loop.
        assert!(!check_if_stale(&state, || panic!(
            "a failed check is still a recent one"
        )));
    }

    #[tokio::test]
    async fn an_update_reports_its_stages_then_asks_for_the_restart() {
        let state = app();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let watching = state.clone();
        let stages = seen.clone();
        start_update(&state, move |progress| {
            progress(Stage::Downloading {
                asset: "zori-v9.9.9.tar.gz".to_owned(),
            });
            stages.lock().unwrap().push(watching.update.lock().phase);
            progress(Stage::Installing);
            stages.lock().unwrap().push(watching.update.lock().phase);
            Ok(Installed {
                tag: "v9.9.9".to_owned(),
                exe: PathBuf::from("/opt/zori/bin/zori"),
            })
        })
        .unwrap();
        assert_eq!(view(&state).phase, Phase::Downloading);
        // A second click while the first runs is refused, not queued.
        let e = start_update(&state, |_| panic!("a second update must not run")).unwrap_err();
        assert_eq!(e.0, StatusCode::CONFLICT);
        // Nor does a check start over a running update.
        assert!(!check_if_stale(&state, || panic!(
            "a check must not start during an update"
        )));

        until(&state, |u| u.restart.is_fired()).await;
        let v = view(&state);
        assert_eq!(v.phase, Phase::Restarting);
        assert_eq!(v.target.as_deref(), Some("v9.9.9"));
        assert!(state.shutdown.is_fired(), "the console drains as on Ctrl-C");
        let u = state.update.lock();
        assert_eq!(u.exe.as_deref(), Some(Path::new("/opt/zori/bin/zori")));
        assert_eq!(
            *seen.lock().unwrap(),
            vec![Phase::Downloading, Phase::Installing]
        );
    }

    #[tokio::test]
    async fn a_failed_update_returns_to_idle_with_its_error_and_no_restart() {
        let state = app();
        start_update(&state, |_| anyhow::bail!("checksum mismatch")).unwrap();
        idle(&state).await;
        let v = view(&state);
        assert!(v.error.as_deref().unwrap().contains("checksum mismatch"));
        assert!(!state.update.restart.is_fired());
        assert!(!state.shutdown.is_fired());
        // …and the next click is accepted again.
        start_update(&state, |progress| {
            progress(Stage::Installing);
            anyhow::bail!("no network")
        })
        .unwrap();
        idle(&state).await;
    }

    #[tokio::test]
    async fn a_check_finishing_over_a_running_update_leaves_its_stage_alone() {
        let state = app();
        let (gate_ask, asked) = std::sync::mpsc::channel::<()>();
        let (gate_job, jobbed) = std::sync::mpsc::channel::<()>();
        check_if_stale(&state, move || {
            asked.recv().unwrap();
            release("v9.9.9", true)
        });
        start_update(&state, move |progress| {
            progress(Stage::Installing);
            jobbed.recv().unwrap();
            anyhow::bail!("stopped on purpose")
        })
        .unwrap();
        gate_ask.send(()).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(
            view(&state).phase,
            Phase::Installing,
            "the check's end is not the update's"
        );
        assert_eq!(
            view(&state).latest.as_deref(),
            Some("v9.9.9"),
            "but its answer is kept"
        );
        gate_job.send(()).unwrap();
        idle(&state).await;
    }

    #[tokio::test]
    async fn a_homebrew_install_is_refused_before_any_job_starts() {
        let state = app();
        state.update.lock().brew = Some(true);
        let e = version_post(State(state.clone())).await.unwrap_err();
        assert_eq!(e.0, StatusCode::BAD_REQUEST);
        assert!(e.1.contains("brew upgrade metravod/tap/zori"), "{}", e.1);
        assert_eq!(view(&state).phase, Phase::Idle);
        assert!(!view(&state).can_update);
    }
}
