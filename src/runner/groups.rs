use super::*;

/// Process groups of currently-spawned children (each == that child's pid,
/// because we spawn with `process_group(0)`). The signal handler walks this to
/// kill the whole tree on Ctrl-C/SIGTERM; a 12-minute orphan burning tokens
/// after the runner died was the motivator.
static RUNNING_GROUPS: StdMutex<Vec<i32>> = StdMutex::new(Vec::new());

/// Register the current child group and unregister it on drop (which fires
/// even on the `?`/panic paths, so a reaped pid never lingers in the list and
/// a later `killpg` never targets a recycled pid).
pub(crate) struct GroupRegistration {
    pgid: Option<i32>,
}

impl GroupRegistration {
    pub(crate) fn register(pid: Option<u32>) -> Self {
        let pgid = pid.map(|p| p as i32);
        if let Some(pg) = pgid {
            RUNNING_GROUPS.lock().unwrap().push(pg);
        }
        Self { pgid }
    }

    pub(super) fn kill_remaining(&self) {
        #[cfg(unix)]
        if let Some(pg) = self.pgid {
            // The leader has not been reaped, so its group ID cannot be reused.
            unsafe { libc::killpg(pg, libc::SIGKILL) };
        }
    }

    pub(super) fn send_sigterm(&self) {
        #[cfg(unix)]
        if let Some(pg) = self.pgid {
            // ESRCH (already gone) is fine to ignore here.
            unsafe { libc::killpg(pg, libc::SIGTERM) };
        }
    }

    /// SIGTERM the group, give it a moment to exit on its own, then SIGKILL.
    /// Reaching the whole group (not just the direct child) is the point: the
    /// agent CLIs spawn their own tool subprocesses.
    pub(super) async fn kill_group(&self) {
        let Some(pg) = self.pgid else { return };
        #[cfg(unix)]
        {
            // ESRCH (already gone) is fine to ignore here.
            unsafe { libc::killpg(pg, libc::SIGTERM) };
            tokio::time::sleep(Duration::from_millis(1500)).await;
            unsafe { libc::killpg(pg, libc::SIGKILL) };
        }
    }
}

/// Observe the leader's exit without releasing its pid. Descendants can keep
/// an output pipe open after that exit. Until capture has drained or killed
/// them it must still be safe to address the original process group.
#[cfg(unix)]
pub(super) async fn wait_for_exit(child: &mut tokio::process::Child) -> std::io::Result<bool> {
    use tokio::signal::unix::{signal, SignalKind};
    let pid = child.id().expect("unreaped child");
    let mut changes = signal(SignalKind::child())?;
    loop {
        // WNOHANG leaves si_pid zero when no exit is available. Subscribe
        // before the check so a child exiting during the check wakes us.
        {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                )
            };
            if result == -1 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if unsafe { info.si_pid() } != 0 {
                return Ok(info.si_code == libc::CLD_EXITED && unsafe { info.si_status() } == 0);
            }
        }
        changes.recv().await;
    }
}

#[cfg(not(unix))]
pub(super) async fn wait_for_exit(child: &mut tokio::process::Child) -> std::io::Result<bool> {
    child.wait().await.map(|s| s.success())
}

impl Drop for GroupRegistration {
    fn drop(&mut self) {
        if let Some(pg) = self.pgid {
            let mut g = RUNNING_GROUPS.lock().unwrap();
            if let Some(pos) = g.iter().position(|&x| x == pg) {
                g.remove(pos);
            }
        }
    }
}

/// Subscribe before spawning work. The result is the conventional process
/// exit code to return once interrupted workers and their artifacts settle.
#[cfg(unix)]
pub fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = i32>> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut int = signal(SignalKind::interrupt())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut hup = signal(SignalKind::hangup())?;
    Ok(async move {
        tokio::select! {
            _ = int.recv() => 130,
            _ = term.recv() => 143,
            _ = hup.recv() => 129,
        }
    })
}

#[cfg(windows)]
pub fn shutdown_signal() -> std::io::Result<impl std::future::Future<Output = i32>> {
    let mut int = tokio::signal::windows::ctrl_c()?;
    Ok(async move {
        int.recv().await;
        130
    })
}

/// Install Ctrl-C / SIGTERM handling. Without this, tearing down the tokio
/// runtime does not run `Drop` on the in-flight `Command`s, so `kill_on_drop`
/// never fires and every agent CLI becomes an orphan. On a signal we kill all
/// live child groups and exit — we do not try to unwind the run.
pub fn install_death_handlers() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        tokio::spawn(async {
            #[cfg(unix)]
            let sig = {
                use tokio::signal::unix::{signal, SignalKind};
                let mut term = match signal(SignalKind::terminate()) {
                    Ok(s) => s,
                    Err(_) => return,
                };
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => "SIGINT",
                    _ = term.recv() => "SIGTERM",
                }
            };
            #[cfg(not(unix))]
            let sig = {
                tokio::signal::ctrl_c().await.ok();
                "SIGINT"
            };
            // die() exits the process, so there is nothing to re-arm: one
            // wait, then every live child group dies with us.
            die(sig);
        });
    });
}

/// Kill every registered child group and exit with a signal-appropriate code.
fn die(sig: &str) -> ! {
    let pgs: Vec<i32> = RUNNING_GROUPS.lock().unwrap().clone();
    if !pgs.is_empty() {
        eprintln!(
            "zori: {sig} received — killing {} running child group(s)",
            pgs.len()
        );
        #[cfg(unix)]
        {
            for &pg in &pgs {
                unsafe { libc::killpg(pg, libc::SIGTERM) };
            }
            std::thread::sleep(Duration::from_millis(1500));
            for &pg in &pgs {
                unsafe { libc::killpg(pg, libc::SIGKILL) };
            }
        }
    }
    // 128 + signal: 130 for SIGINT, 143 for SIGTERM (conventional).
    std::process::exit(if sig == "SIGTERM" { 143 } else { 130 });
}
