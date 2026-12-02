#![cfg(unix)]

use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::time::Duration;

use zori::artifacts::{self, Manifest};

struct RunFixture {
    root: PathBuf,
}

impl RunFixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(artifacts::new_run_id("zori-cli-test"));
        std::fs::create_dir(&root).unwrap();
        Self { root }
    }

    async fn run(&self, yaml: &str, args: &[&str]) -> Output {
        let flow = self.root.join("flow.yml");
        std::fs::write(&flow, yaml).unwrap();
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
        command
            .current_dir(&self.root)
            .env(artifacts::RUNS_ROOT_ENV, self.root.join("runs"))
            .args(["run", flow.to_str().unwrap()])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().unwrap();
        // Keep a redirected stdin open throughout the run. A blocking prompt
        // would hang even though no answer will ever arrive.
        let _stdin = child.stdin.take().unwrap();
        tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
            .await
            .expect("CLI should finish without reading piped stdin")
            .unwrap()
    }

    fn run_dir(&self) -> PathBuf {
        let entries = std::fs::read_dir(self.root.join("runs")).unwrap();
        let dirs: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
        assert_eq!(dirs.len(), 1);
        dirs.into_iter().next().unwrap()
    }
}

impl Drop for RunFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn signal(pid: u32, sig: &str) {
    let status = std::process::Command::new("/bin/kill")
        .arg(sig)
        .arg(pid.to_string())
        .status()
        .unwrap();
    assert!(status.success(), "kill {sig} {pid} failed: {status}");
}

fn pid_exists(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .arg("-0")
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn http_get(port: u16, path: &str) -> std::io::Result<String> {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

/// End-to-end regression for the incident: SIGTERM the console while an
/// attempt is in flight. The child must be killed as an interruption, no
/// watchdog retry may be spawned, terminal state must reach state.json before
/// exit, and a restarted console must reload that honest state.
#[tokio::test]
async fn ui_sigterm_mid_attempt_settles_then_reloads() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("ui-runs");
    let flows_root = fixture.root.join("ui-flows");
    let pid_file = fixture.root.join("sleeper.pid");
    let flow = fixture.root.join("ui-flow.yml");
    std::fs::write(
        &flow,
        format!(
            r#"
name: ui-shutdown
watchdog: {{retry: 2, nudges: 0, ask: false}}
harnesses:
  sleeper:
    command:
      - sh
      - -c
      - |
          sleep 60 & echo $! > '{}'; wait
    prompt_via: stdin
tasks:
  - {{id: work, harness: sleeper, in: start}}
"#,
            pid_file.display()
        ),
    )
    .unwrap();

    let port = free_port();
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    command
        .current_dir(&fixture.root)
        .arg("ui")
        .arg(&flow)
        .arg("--bind")
        .arg(format!("127.0.0.1:{port}"))
        .arg("--runs-root")
        .arg(&runs_root)
        .arg("--flows-root")
        .arg(&flows_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().unwrap();
    let server_pid = child.id().unwrap();

    let mut run_dir = None;
    for _ in 0..200 {
        if let Ok(entries) = std::fs::read_dir(&runs_root) {
            for entry in entries.flatten() {
                let candidate = entry.path();
                let Ok(text) = std::fs::read_to_string(candidate.join("state.json")) else {
                    continue;
                };
                let Ok(state) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if state["nodes"]["work"]["status"] == "running" {
                    run_dir = Some(candidate);
                    break;
                }
            }
        }
        if run_dir.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let run_dir = run_dir.expect("work node reaches running");
    for _ in 0..100 {
        if pid_file.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let sleeper_pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("sleeper wrote its pid")
        .trim()
        .parse()
        .unwrap();
    assert!(pid_exists(sleeper_pid));

    // An established request with a stalled body must not prevent the final
    // snapshot or keep the supervisor alive after its workers have exited.
    use std::io::Write;
    let mut stalled = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(stalled, "POST /api/runs HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{{").unwrap();
    signal(server_pid, "-TERM");
    let output = tokio::time::timeout(Duration::from_secs(15), child.wait_with_output())
        .await
        .expect("server exits after SIGTERM")
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(143),
        "SIGTERM keeps its conventional status after settlement\nstdout:{}\nstderr:{:?}",
        String::from_utf8_lossy(&output.stdout),
        output.stderr
    );

    for _ in 0..100 {
        if !pid_exists(sleeper_pid) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !pid_exists(sleeper_pid),
        "the child process group must not be orphaned"
    );

    let state: serde_json::Value = serde_json::from_slice(
        &std::fs::read(run_dir.join("state.json")).expect("terminal state is persisted"),
    )
    .unwrap();
    assert_eq!(state["status"], "stopped", "{state}");
    assert_eq!(state["nodes"]["work"]["status"], "stopped", "{state}");
    assert!(
        state["nodes"]["work"]["stderr"]
            .as_str()
            .unwrap_or_default()
            .contains("interrupted by zori shutdown"),
        "{}",
        state["nodes"]["work"]["stderr"]
    );
    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(run_dir.join("manifest.json")).expect("manifest is persisted"),
    )
    .unwrap();
    let attempts = manifest["tasks"]["work"]["attempts"].as_object().unwrap();
    assert_eq!(
        attempts.len(),
        1,
        "shutdown must not trigger retry r1: {attempts:?}"
    );
    assert_eq!(attempts["r0"]["status"], "stopped");

    // Restart with the same runs root and no initial flow: the reloaded run
    // must expose the terminal interrupted state rather than zombie running.
    let reload_port = free_port();
    let mut reload = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    reload
        .current_dir(&fixture.root)
        .arg("ui")
        .arg("--bind")
        .arg(format!("127.0.0.1:{reload_port}"))
        .arg("--runs-root")
        .arg(&runs_root)
        .arg("--flows-root")
        .arg(&flows_root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut reloaded = reload.spawn().unwrap();
    let run_id = run_dir.file_name().unwrap().to_string_lossy().to_string();
    let mut body = String::new();
    for _ in 0..100 {
        if let Ok(response) = http_get(reload_port, &format!("/api/runs/{run_id}")) {
            if let Some((_, b)) = response.split_once("\r\n\r\n") {
                body = b.to_string();
                if body.contains("\"status\"") {
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let reloaded_state: serde_json::Value = serde_json::from_str(&body)
        .unwrap_or_else(|e| panic!("valid reloaded run JSON: {e}\nbody:{body}"));
    assert_eq!(
        reloaded_state["nodes"]["work"]["status"], "stopped",
        "{reloaded_state}"
    );
    assert_eq!(reloaded_state["status"], "stopped", "{reloaded_state}");
    if let Some(pid) = reloaded.id() {
        signal(pid, "-TERM");
    }
    let _ = tokio::time::timeout(Duration::from_secs(10), reloaded.wait()).await;
}

#[tokio::test]
async fn terminal_hangup_settles_attempt_before_exit() {
    let fixture = RunFixture::new();
    std::fs::write(
        fixture.root.join("flow.yml"),
        r#"
name: cli-interruption
watchdog: {retry: 2}
harnesses:
  sleeper:
    command: [sh, -c, 'echo $$ > "$ZORI_RUN_DIR/pid"; exec sleep 20']
tasks:
  - {id: work, harness: sleeper, in: go}
"#,
    )
    .unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"))
        .current_dir(&fixture.root)
        .env(artifacts::RUNS_ROOT_ENV, fixture.root.join("runs"))
        .args(["run", "flow.yml"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (run, pid) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(entries) = std::fs::read_dir(fixture.root.join("runs")) {
                for entry in entries.flatten() {
                    let dir = entry.path();
                    if let Ok(pid) = std::fs::read_to_string(dir.join("pid")) {
                        if let Ok(pid) = pid.trim().parse::<u32>() {
                            return (dir, pid);
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    signal(child.id().unwrap(), "-HUP");
    let status = tokio::time::timeout(Duration::from_secs(8), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.code(), Some(129));
    assert!(!pid_exists(pid));
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(run.join("manifest.json")).unwrap()).unwrap();
    let attempts = &manifest.tasks["work"].attempts;
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts["r0"].status, "stopped");
    assert_eq!(
        attempts["r0"].error.as_deref(),
        Some("interrupted by zori shutdown")
    );
}

#[tokio::test]
async fn run_retries_a_required_failure_and_exits_one() {
    let fixture = RunFixture::new();
    let output = fixture
        .run(
            r#"
name: required-failure
inputs: {prompt: default}
harnesses:
  failing: {command: ["sh", "-c", "cat && echo diagnostic >&2 && exit 7"], prompt_via: stdin}
tasks:
  - {id: required, harness: failing, in: "${inputs.prompt}"}
  - {id: dependent, harness: echo, in: waiting, depends_on: [required]}
"#,
            &["--input", "prompt=overridden"],
        )
        .await;

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{stdout}\n{:?}",
        output.stderr
    );
    for line in [
        "[required] started",
        "[required] [watchdog] attempt failed",
        "[required] failed exited with code 7",
        "[dependent] skipped",
        "0 done, 1 failed, 1 skipped",
    ] {
        assert!(stdout.contains(line), "missing {line:?} in {stdout}");
    }
    let run_dir = fixture.run_dir();
    let manifest: Manifest =
        serde_json::from_slice(&std::fs::read(run_dir.join("manifest.json")).unwrap()).unwrap();
    let attempts = &manifest.tasks["required"].attempts;
    assert_eq!(attempts.len(), 2, "the tracked watchdog retries by default");
    for nonce in ["r0", "r1"] {
        assert_eq!(attempts[nonce].exit_code, Some(7));
        let dir = run_dir.join("tasks/required").join(nonce);
        assert_eq!(
            std::fs::read_to_string(dir.join("out.txt")).unwrap(),
            "overridden\n"
        );
        assert!(std::fs::read_to_string(dir.join("err.txt"))
            .unwrap()
            .contains("diagnostic"));
    }
    assert!(manifest.tasks["dependent"].attempts.contains_key("skipped"));
}

#[tokio::test]
async fn run_reports_optional_failure_as_degraded() {
    let fixture = RunFixture::new();
    let output = fixture
        .run(
            r#"
name: optional-failure
harnesses:
  failing: {command: ["sh", "-c", "exit 7"], prompt_via: stdin}
tasks:
  - {id: optional, harness: failing, in: test, optional: true}
  - {id: dependent, harness: echo, in: "${steps.optional.output}", depends_on: [optional]}
"#,
            &[],
        )
        .await;

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{stdout}\n{:?}", output.stderr);
    assert!(stdout.contains("[dependent] done"), "{stdout}");
    assert!(
        stdout.contains("1 done, 0 failed, 0 skipped, 1 degraded (best-effort)"),
        "{stdout}"
    );
    let out =
        std::fs::read_to_string(fixture.run_dir().join("tasks/dependent/r0/out.txt")).unwrap();
    assert!(out.contains("did not complete"), "{out}");
}

#[tokio::test]
async fn redirected_stdin_uses_unattended_answers() {
    let fixture = RunFixture::new();
    let yaml = r#"
name: question
watchdog: {unattended: false}
tasks:
  - {id: question, harness: echo, in: "ASK: which format?", watchdog: {unattended: false}}
"#;
    let preview = fixture.run(yaml, &["--dry-run"]).await;
    assert!(preview.status.success());
    assert!(!fixture.root.join("runs").exists());

    let output = fixture.run(yaml, &[]).await;
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{stdout}\n{:?}", output.stderr);
    assert!(stdout.contains("auto-answering"), "{stdout}");
    assert!(stdout.contains("1 done, 0 failed, 0 skipped"), "{stdout}");
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
}
