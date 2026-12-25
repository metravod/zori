//! Run an objective check under the same process-group and stop rules as a task.
use super::*;
use crate::derby::CheckResult;
use tokio::io::AsyncReadExt;

pub(crate) async fn run_check_command(
    command: &str,
    cwd: &Path,
    timeout_secs: u64,
    stop: &StopSet,
) -> CheckResult {
    let started = Instant::now();
    let mut cmd = Command::new("sh");
    crate::auth::scrub_tokio_command(&mut cmd);
    cmd.args(["-c", &format!("exec 2>&1\n{command}")])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = match stop.spawn(&mut cmd) {
        Ok(Some(child)) => child,
        Ok(None) => return CheckResult::not_run("stopped"),
        Err(e) => {
            return CheckResult {
                log_tail: e.to_string(),
                ..CheckResult::not_run("spawn-error")
            }
        }
    };
    let group = GroupRegistration::register(child.id());
    let mut pipe = child.stdout.take().expect("piped check output");
    let mut tail = std::collections::VecDeque::new();
    let read = async {
        let mut buf = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let discard = (tail.len() + n).saturating_sub(16 * 1024);
            tail.drain(..discard);
            tail.extend(&buf[..n]);
        }
    };
    // Keep the leader unreaped while descendants may still hold its pipe.
    // The deadline covers both the process and the log drain.
    let (timed_out, stopped) = tokio::select! {
        _ = async { tokio::join!(read, async { let _ = groups::wait_for_exit(&mut child).await; }); } => (false, false),
        _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => (true, false),
        _ = stop.fired() => (false, true),
    };
    #[cfg(unix)]
    group.kill_remaining();
    if timed_out || stopped {
        let _ = child.start_kill();
    }
    let status = child.wait().await.ok();
    CheckResult {
        ran: true,
        exit_code: status
            .filter(|_| !timed_out && !stopped)
            .and_then(|s| s.code()),
        timed_out,
        reason: stopped.then(|| "stopped".into()),
        duration_secs: started.elapsed().as_secs(),
        log_tail: crate::derby::tail_log(tail.make_contiguous()),
        flaky: false,
        repeats: Vec::new(),
    }
}
