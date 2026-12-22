#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use zori::artifacts::{self, Manifest};

/// Integration tests launch zori as an operator-facing subprocess. When the
/// test suite itself runs inside a zori node, the parent environment carries
/// scoped agent credentials that would make those subprocesses talk to the
/// outer control plane instead of the isolated fixture. Strip the injected
/// runtime identity unless a test explicitly passes its own value below.
macro_rules! scrub_agent_runtime_env {
    ($command:expr) => {{
        for key in [
            zori::control::ENV_RUN_ID,
            zori::control::ENV_NODE_ID,
            zori::control::ENV_ENDPOINT,
            zori::control::ENV_TOKEN,
            "ZORI_RUN_DIR",
            "ZORI_TASK_DIR",
            "ZORI_TASK_WORK",
            "ZORI_PROJECT_DIR",
        ] {
            $command.env_remove(key);
        }
    }};
}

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
        scrub_agent_runtime_env!(command);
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
    let home = fixture.root.join("home");
    std::fs::create_dir(&home).unwrap();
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
    scrub_agent_runtime_env!(command);
    command
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .env_remove("ZORI_AUTH_PASSWORD")
        .env_remove("ZORI_AUTH_PASSWORD_HASH")
        .env_remove("ZORI_AUTH_TOKEN")
        .env_remove("ZORI_AUTH_SESSION_SECRET")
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

    let state: serde_json::Value =
        semantic_run_state(&run_dir).expect("terminal state is persisted and hydrates");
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
    scrub_agent_runtime_env!(reload);
    reload
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .env_remove("ZORI_AUTH_PASSWORD")
        .env_remove("ZORI_AUTH_PASSWORD_HASH")
        .env_remove("ZORI_AUTH_TOKEN")
        .env_remove("ZORI_AUTH_SESSION_SECRET")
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
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(command);
    let mut child = command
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

#[tokio::test]
async fn auth_cli_lifecycle_and_public_url_exposure_guard() {
    let fixture = RunFixture::new();
    let home = fixture.root.join("home");
    std::fs::create_dir(&home).unwrap();

    let run_zori = |args: &[&str], stdin_data: Option<&str>| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_zori"));
        scrub_agent_runtime_env!(cmd);
        cmd.current_dir(&fixture.root)
            .env("HOME", &home)
            .env_remove("ZORI_AUTH_PASSWORD")
            .env_remove("ZORI_AUTH_PASSWORD_HASH")
            .env_remove("ZORI_AUTH_TOKEN")
            .env_remove("ZORI_PUBLIC_URL")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        if let Some(input) = stdin_data {
            use std::io::Write as _;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        drop(child.stdin.take());
        child.wait_with_output().unwrap()
    };

    // 1. Without auth configured, exposing --public-url refuses to start.
    let port = free_port();
    let refused = run_zori(
        &[
            "ui",
            "--bind",
            &format!("127.0.0.1:{port}"),
            "--public-url",
            "https://zori.example.com",
        ],
        None,
    );
    assert!(!refused.status.success(), "must refuse naked --public-url");
    let refused_err = String::from_utf8(refused.stderr).unwrap();
    assert!(
        refused_err.contains("zori auth set-password"),
        "{refused_err}"
    );

    // 2. Set password via --password-stdin, verify status, create/list/revoke token, revoke, disable.
    let set_pw = run_zori(
        &["auth", "set-password", "--password-stdin"],
        Some("horse-battery-staple\n"),
    );
    assert!(
        set_pw.status.success(),
        "{}",
        String::from_utf8_lossy(&set_pw.stderr)
    );
    // 2a. Authenticated non-loopback bind without --allow-insecure-http is refused.
    let refused_http = run_zori(&["ui", "--bind", &format!("0.0.0.0:{port}")], None);
    assert!(
        !refused_http.status.success(),
        "must refuse plain-HTTP non-loopback bind with auth unless --allow-insecure-http"
    );
    let refused_http_err = String::from_utf8(refused_http.stderr).unwrap();
    assert!(
        refused_http_err.contains("--allow-insecure-http"),
        "{refused_http_err}"
    );
    let status = run_zori(&["auth", "status"], None);
    let status_out = String::from_utf8(status.stdout).unwrap();
    assert!(status_out.contains("auth:     enabled"), "{status_out}");
    assert!(
        status_out.contains("password: configured (file)"),
        "{status_out}"
    );

    let created = run_zori(&["auth", "token", "create", "phone"], None);
    assert!(created.status.success());
    let created_out = String::from_utf8(created.stdout).unwrap();
    assert!(created_out.contains("zori_"), "{created_out}");

    let listed = run_zori(&["auth", "token", "list"], None);
    let listed_out = String::from_utf8(listed.stdout).unwrap();
    assert!(listed_out.contains("phone"), "{listed_out}");

    let revoked_tok = run_zori(&["auth", "token", "revoke", "phone"], None);
    assert!(revoked_tok.status.success());

    let revoked_sess = run_zori(&["auth", "revoke"], None);
    assert!(revoked_sess.status.success());

    let disabled = run_zori(&["auth", "disable"], None);
    assert!(disabled.status.success());
    let after = run_zori(&["auth", "status"], None);
    let after_out = String::from_utf8(after.stdout).unwrap();
    assert!(after_out.contains("auth:     disabled"), "{after_out}");
}

#[tokio::test]
async fn spawned_tasks_do_not_inherit_zori_auth_secret_env_vars() {
    let fixture = RunFixture::new();
    let flow = fixture.root.join("env-leak.yml");
    std::fs::write(
        &flow,
        r#"
name: env-scrub
harnesses:
  envcheck:
    command: ["sh", "-c", "env"]
    prompt_via: stdin
tasks:
  - {id: dump, harness: envcheck, in: check}
"#,
    )
    .unwrap();

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(command);
    let output = command
        .current_dir(&fixture.root)
        .env(artifacts::RUNS_ROOT_ENV, fixture.root.join("runs"))
        .env("ZORI_AUTH_PASSWORD", "super-secret-pw")
        .env(
            "ZORI_AUTH_PASSWORD_HASH",
            "$argon2id$v=19$m=19456,t=2,p=1$fake$fake",
        )
        .env("ZORI_AUTH_TOKEN", "zori_secret_bearer_token")
        .env("ZORI_AUTH_SESSION_SECRET", "super-secret-hmac-key")
        .args(["run", flow.to_str().unwrap()])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let task_out =
        std::fs::read_to_string(fixture.run_dir().join("tasks/dump/r0/out.txt")).unwrap();
    for secret in [
        "ZORI_AUTH_PASSWORD=",
        "ZORI_AUTH_PASSWORD_HASH=",
        "ZORI_AUTH_TOKEN=",
        "ZORI_AUTH_SESSION_SECRET=",
        "super-secret-pw",
        "zori_secret_bearer_token",
        "super-secret-hmac-key",
    ] {
        assert!(
            !task_out.contains(secret),
            "spawned task environment leaked {secret}:\n{task_out}"
        );
    }
}

#[tokio::test]
async fn runtime_cli_headless_disk_fallback_preserves_inputs_and_edges() {
    let fixture = RunFixture::new();
    let yaml = r#"
name: offline-context
team_context: true
inputs:
  goal: yaml default goal
tasks:
  - id: first
    harness: echo
    in: first output
  - id: second
    harness: echo
    depends_on: [first]
    in: consume upstream
"#;
    let run = fixture
        .run(yaml, &["--input", "goal=runtime override goal"])
        .await;
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let run_dir = fixture.run_dir();
    let run_id = run_dir.file_name().unwrap().to_str().unwrap().to_string();
    // The run-owned snapshot, not the original file, must be enough for offline context.
    std::fs::remove_file(fixture.root.join("flow.yml")).unwrap();

    let home = fixture.root.join("home");
    std::fs::create_dir(&home).unwrap();
    let mut out_cmd = std::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(out_cmd);
    let out = out_cmd
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .env(artifacts::RUNS_ROOT_ENV, fixture.root.join("runs"))
        .args(["context", "--run", &run_id, "--node", "second", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ctx: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ctx["goal"], "runtime override goal");
    assert_eq!(ctx["identity"]["depends_on"], serde_json::json!(["first"]));
    assert_eq!(ctx["colleagues"][0]["node"], "first");
    assert_eq!(ctx["colleagues"][0]["relation"], "upstream");

    let mut fleet_cmd = std::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(fleet_cmd);
    let fleet = fleet_cmd
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .env(artifacts::RUNS_ROOT_ENV, fixture.root.join("runs"))
        .args(["fleet", "--json"])
        .output()
        .unwrap();
    assert!(fleet.status.success());
    let fleet: serde_json::Value = serde_json::from_slice(&fleet.stdout).unwrap();
    assert!(fleet["huskies"].is_array());
    assert!(fleet["builtin_huskies"].as_array().is_some_and(|items| {
        !items.is_empty() && items.iter().all(|item| item["builtin"] == true)
    }));
}

#[tokio::test]
async fn runtime_cli_live_agent_and_operator_commands_and_disk_fallback() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("ui-runs");
    let flows_root = fixture.root.join("ui-flows");
    let home = fixture.root.join("home");
    std::fs::create_dir(&home).unwrap();
    let port = free_port();
    let zori_bin = env!("CARGO_BIN_EXE_zori");

    let script = format!(
        r#"set -eu
cat >/dev/null
echo "WHOAMI=$("{zori_bin}" whoami --json)"
echo "TEAM=$("{zori_bin}" team --json)"
echo "CONTEXT=$("{zori_bin}" context --json)"
echo "FIRST_OUT=$("{zori_bin}" output first --json)"
echo "FLEET=$("{zori_bin}" fleet --json)"
"#
    );
    let flow = fixture.root.join("cli-live.yml");
    std::fs::write(
        &flow,
        format!(
            r#"
name: cli-live
team_context: true
inputs:
  goal: Verify live runtime CLI
harnesses:
  agent_sh:
    command: ["sh", "-c", {script:?}]
    prompt_via: stdin
tasks:
  - id: first
    harness: echo
    in: hello from first
  - id: second
    harness: agent_sh
    depends_on: [first]
    in: inspect live runtime via zori cli
"#
        ),
    )
    .unwrap();

    let mut ui_cmd = tokio::process::Command::new(zori_bin);
    scrub_agent_runtime_env!(ui_cmd);
    let mut ui = ui_cmd
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .args([
            "ui",
            flow.to_str().unwrap(),
            "--input",
            "goal=Live override goal",
            "--bind",
            &format!("127.0.0.1:{port}"),
            "--runs-root",
            runs_root.to_str().unwrap(),
            "--flows-root",
            flows_root.to_str().unwrap(),
            "--no-auth",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // Wait for `.zori-control.json` to appear and server to be reachable.
    let control_file = runs_root.join(".zori-control.json");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if control_file.is_file() && http_get(port, "/api/runs").is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(control_file.is_file(), "control file was not written");

    let run_cli = |args: &[&str]| -> Output {
        let mut cmd = std::process::Command::new(zori_bin);
        scrub_agent_runtime_env!(cmd);
        cmd.current_dir(&fixture.root)
            .env("HOME", &home)
            .env(artifacts::RUNS_ROOT_ENV, &runs_root)
            .args(args)
            .output()
            .unwrap()
    };

    // 1. Auto-discovered `zori runs --json` lists the booted run.
    let runs_out = run_cli(&["runs", "--json"]);
    assert!(
        runs_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&runs_out.stderr)
    );
    let runs: serde_json::Value = serde_json::from_slice(&runs_out.stdout).unwrap();
    let run_id = runs[0]["run_id"].as_str().unwrap().to_string();
    assert_eq!(runs[0]["source"], "live");

    // 2. `zori wait <run_id> --json` waits via SSE until the run completes.
    let wait_out = run_cli(&["wait", &run_id, "--timeout", "15", "--json"]);
    assert!(
        wait_out.status.success(),
        "wait failed: stdout={} stderr={}",
        String::from_utf8_lossy(&wait_out.stdout),
        String::from_utf8_lossy(&wait_out.stderr)
    );
    let wait_json: serde_json::Value = serde_json::from_slice(&wait_out.stdout).unwrap();
    assert_eq!(wait_json["status"], "completed");

    // 3. Verify the in-node agent successfully called `whoami`, `team`, `context`, `output`, `fleet`
    //    using its ephemeral scoped ZORI_TOKEN + ZORI_ENDPOINT!
    let second_out = run_cli(&["node", "output", &run_id, "second", "--json"]);
    assert!(second_out.status.success());
    let second_json: serde_json::Value = serde_json::from_slice(&second_out.stdout).unwrap();
    let body = second_json["output"].as_str().unwrap();
    assert!(body.contains(r#""kind": "agent""#), "{body}");
    assert!(body.contains(r#""node": "second""#), "{body}");
    assert!(body.contains("hello from first"), "{body}");
    assert!(body.contains("Live override goal"), "{body}");
    assert!(!body.contains("Goal: Verify live runtime CLI"), "{body}");
    assert!(body.contains(r#""huskies""#), "{body}");

    // 4. Operator dynamically adds a node via `zori node add`, waits for it, then steers it!
    let add_out = run_cli(&[
        "node",
        "add",
        &run_id,
        "--id",
        "extra",
        "--harness",
        "echo",
        "--after",
        "second",
        "--prompt",
        "added from cli",
        "--json",
    ]);
    assert!(
        add_out.status.success(),
        "node add failed: {}",
        String::from_utf8_lossy(&add_out.stderr)
    );
    let wait_extra = run_cli(&["wait", &run_id, "extra", "--timeout", "10", "--json"]);
    assert!(wait_extra.status.success());
    let extra_json: serde_json::Value = serde_json::from_slice(&wait_extra.stdout).unwrap();
    assert_eq!(extra_json["status"], "done");
    assert!(extra_json["output"]
        .as_str()
        .unwrap()
        .contains("added from cli"));

    let steer_out = run_cli(&[
        "node",
        "steer",
        &run_id,
        "extra",
        "follow up turn",
        "--json",
    ]);
    assert!(
        steer_out.status.success(),
        "steer failed: {}",
        String::from_utf8_lossy(&steer_out.stderr)
    );
    let wait_steer = run_cli(&["wait", &run_id, "extra", "--timeout", "10", "--json"]);
    assert!(wait_steer.status.success());
    let steer_json: serde_json::Value = serde_json::from_slice(&wait_steer.stdout).unwrap();
    assert_eq!(steer_json["output"], "follow up turn");

    // 5. Gracefully stop `zori ui`, verify `.zori-control.json` is removed, and verify disk fallback!
    signal(ui.id().unwrap(), "-TERM");
    let exit = tokio::time::timeout(Duration::from_secs(10), ui.wait())
        .await
        .expect("zori ui should exit on SIGTERM")
        .unwrap();
    assert!(!exit.success() || exit.code() == Some(143) || exit.code() == Some(0));
    assert!(
        !control_file.exists(),
        ".zori-control.json should be cleaned up on graceful shutdown"
    );

    let offline_runs = run_cli(&["runs", "--json"]);
    assert!(offline_runs.status.success());
    let offline_json: serde_json::Value = serde_json::from_slice(&offline_runs.stdout).unwrap();
    assert_eq!(offline_json[0]["run_id"], run_id);
    assert_eq!(offline_json[0]["source"], "disk");

    let offline_out = run_cli(&["node", "output", &run_id, "extra", "--json"]);
    assert!(offline_out.status.success());
    let offline_node: serde_json::Value = serde_json::from_slice(&offline_out.stdout).unwrap();
    assert_eq!(offline_node["output"], "follow up turn");
}

async fn operator_cli(root: &std::path::Path, args: &[&str]) -> Output {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(command);
    command
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env_remove("ZORI_AUTH_PASSWORD")
        .env_remove("ZORI_AUTH_PASSWORD_HASH")
        .env_remove("ZORI_AUTH_TOKEN")
        .env_remove("ZORI_TOKEN")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .unwrap()
}

fn mock_http_endpoint(
    response_json: &str,
) -> (
    String,
    std::sync::mpsc::Receiver<String>,
    std::thread::JoinHandle<()>,
) {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let response_json = response_json.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = Vec::new();
        let mut buf = [0_u8; 4096];
        let mut header_end = None;
        let mut content_len = 0_usize;
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&buf[..n]);
            if header_end.is_none() {
                header_end = bytes
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|pos| pos + 4);
                if let Some(end) = header_end {
                    let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
                    content_len = headers
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                }
            }
            if let Some(end) = header_end {
                if bytes.len() >= end + content_len {
                    break;
                }
            }
        }
        let end = header_end.unwrap_or(bytes.len());
        let head = String::from_utf8_lossy(&bytes[..end]).to_string();
        let request_line = head.lines().next().unwrap_or_default().to_string();
        let body = if bytes.len() >= end {
            String::from_utf8_lossy(&bytes[end..]).to_string()
        } else {
            String::new()
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_json.len(),
            response_json
        );
        stream.write_all(response.as_bytes()).unwrap();
        tx.send(format!("{request_line}\n{body}")).unwrap();
    });
    (format!("http://127.0.0.1:{port}"), rx, handle)
}

fn assert_cli_ok(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn semantic_run_state(dir: &std::path::Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(dir.join("state.json")).ok()?;
    let mut state: zori::state::RunState = serde_json::from_str(&text).ok()?;
    // Integration assertions historically read the full state shape. Since
    // v1 detail offload, state.json is the bounded projection; hydrate the
    // per-node journal here when the test is asserting user-visible content.
    zori::state::hydrate_run_details(&mut state);
    serde_json::to_value(state).ok()
}

fn ui_run_state(runs_root: &std::path::Path) -> Option<(PathBuf, serde_json::Value)> {
    let mut dirs: Vec<_> = std::fs::read_dir(runs_root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    let dir = dirs.into_iter().next()?;
    let state = semantic_run_state(&dir)?;
    Some((dir, state))
}

async fn wait_for_state(
    runs_root: &std::path::Path,
    description: &str,
    mut predicate: impl FnMut(&serde_json::Value) -> bool,
) -> (PathBuf, serde_json::Value) {
    for _ in 0..240 {
        if let Some((dir, state)) = ui_run_state(runs_root) {
            if predicate(&state) {
                return (dir, state);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let latest = ui_run_state(runs_root).map(|(_, state)| state);
    panic!(
        "timed out waiting for {description}; latest state: {}",
        latest
            .map(|state| serde_json::to_string_pretty(&state).unwrap())
            .unwrap_or_else(|| "<none>".to_string())
    );
}

/// Live control-plane smoke for the orchestration CLI surface: scripted
/// harness processes use their injected scoped credentials to spawn a formal
/// reviewer, submit a changes-requested verdict, and approve the next round,
/// while the operator drives the assisted action queue through `zori runs`.
#[tokio::test]
async fn orchestration_cli_smoke_assisted_iteration_and_operator_actions() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("ui-runs");
    let flows_root = fixture.root.join("ui-flows");
    let home = fixture.root.join("home");
    let log_dir = fixture.root.join("orchestration-cli");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&log_dir).unwrap();

    let script_path = fixture.root.join("orchestrated-agent.sh");
    let script = r#"#!/bin/sh
set -eu
cat >/dev/null
log=__LOGDIR__
bin=${ZORI_BIN_UNDER_TEST:?missing zori binary path}
node=${ZORI_NODE_ID:?missing node id}
case "$node" in
  executor)
    "$bin" spawn --id reviewer --harness agent --after self --reviews self \
      --task "Review implementation v1" --reason "independent review" --json \
      > "$log/spawn-reviewer.json"
    "$bin" spawn --id helper --harness agent --after self \
      --task "Offer optional helper" --reason "reject-path coverage" --json \
      > "$log/spawn-helper.json"
    printf 'executor v1 output\n'
    ;;
  reviewer)
    "$bin" verdict request-changes --summary "implementation still races" \
      --finding "high:src/main.rs:10:close the race" --json \
      > "$log/verdict-v1.json"
    printf 'reviewer v1 output\n'
    ;;
  executor-v2)
    printf 'executor v2 fixed output\n'
    ;;
  reviewer-v2)
    "$bin" feedback executor-v2 --message "fixed and verified" --verdict approved --json \
      > "$log/verdict-v2.json"
    printf 'reviewer v2 approved\n'
    ;;
  deploy)
    printf 'deploy completed\n'
    ;;
  helper)
    printf 'helper unexpectedly ran\n'
    exit 42
    ;;
  *)
    printf 'unexpected node %s\n' "$node"
    exit 42
    ;;
esac
"#;
    std::fs::write(
        &script_path,
        script.replace("__LOGDIR__", &log_dir.display().to_string()),
    )
    .unwrap();
    let flow = fixture.root.join("orchestrated.yml");
    std::fs::write(
        &flow,
        format!(
            r#"
name: orchestrated-cli
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
orchestration:
  mode: assisted
  max_nodes: 8
  max_depth: 2
  max_review_rounds: 2
harnesses:
  agent:
    command: [sh, "{script}"]
    prompt_via: stdin
tasks:
  - {{id: executor, harness: agent, in: implement the feature, workspace: task}}
  - {{id: deploy, harness: agent, in: deploy the accepted implementation, depends_on: [executor], workspace: task}}
"#,
            script = script_path.display()
        ),
    )
    .unwrap();

    let port = free_port();
    let endpoint = format!("http://127.0.0.1:{port}");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(command);
    command
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .env("ZORI_BIN_UNDER_TEST", env!("CARGO_BIN_EXE_zori"))
        .env_remove("ZORI_AUTH_PASSWORD")
        .env_remove("ZORI_AUTH_PASSWORD_HASH")
        .env_remove("ZORI_AUTH_TOKEN")
        .env_remove("ZORI_AUTH_SESSION_SECRET")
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

    let (run_dir, initial) = wait_for_state(&runs_root, "two queued spawn actions", |state| {
        state["nodes"]["executor"]["status"] == "done"
            && state["pending_actions"]
                .as_array()
                .is_some_and(|actions| actions.len() == 2)
    })
    .await;
    let run_id = run_dir.file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(initial["pending_actions"][0]["id"], "act-1");
    assert_eq!(initial["pending_actions"][1]["id"], "act-2");

    let text_list = operator_cli(
        &fixture.root,
        &["runs", "actions", &run_id, "--endpoint", &endpoint],
    )
    .await;
    assert_cli_ok(&text_list, "zori runs actions");
    let text_list = String::from_utf8(text_list.stdout).unwrap();
    assert!(text_list.contains("act-1"), "{text_list}");
    assert!(text_list.contains("act-2"), "{text_list}");
    assert!(text_list.contains("spawn"), "{text_list}");

    let json_list = operator_cli(
        &fixture.root,
        &[
            "runs",
            "actions",
            &run_id,
            "--endpoint",
            &endpoint,
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&json_list, "zori runs actions --json");
    let actions: serde_json::Value = serde_json::from_slice(&json_list.stdout).unwrap();
    assert_eq!(actions.as_array().unwrap().len(), 2);

    let rejected = operator_cli(
        &fixture.root,
        &[
            "runs",
            "reject",
            &run_id,
            "act-2",
            "--endpoint",
            &endpoint,
            "--reason",
            "optional helper is unnecessary",
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&rejected, "zori runs reject");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&rejected.stdout).unwrap()["status"],
        "rejected"
    );
    let approved = operator_cli(
        &fixture.root,
        &[
            "runs",
            "approve",
            &run_id,
            "act-1",
            "--endpoint",
            &endpoint,
            "--note",
            "review is required",
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&approved, "zori runs approve");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&approved.stdout).unwrap()["status"],
        "approved"
    );

    wait_for_state(&runs_root, "queued feedback iteration", |state| {
        state["pending_actions"].as_array().is_some_and(|actions| {
            actions.iter().any(|action| {
                action["id"] == "act-3"
                    && action["status"] == "pending"
                    && action["kind"] == "feedback-iteration"
            })
        })
    })
    .await;
    let approved_iteration = operator_cli(
        &fixture.root,
        &[
            "runs",
            "approve",
            &run_id,
            "act-3",
            "--endpoint",
            &endpoint,
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&approved_iteration, "zori runs approve act-3");

    let (_, final_state) = wait_for_state(&runs_root, "completed orchestrated run", |state| {
        state["status"] == "completed"
    })
    .await;
    let nodes = &final_state["nodes"];
    assert_eq!(nodes["reviewer"]["status"], "done");
    assert_eq!(nodes["executor-v2"]["output"], "executor v2 fixed output\n");
    assert_eq!(
        nodes["reviewer-v2"]["review_verdict"]["verdict"],
        "approved"
    );
    assert_eq!(nodes["deploy"]["output"], "deploy completed\n");
    assert!(
        nodes.get("helper").is_none(),
        "rejected spawn never enters the graph"
    );
    let actions = final_state["pending_actions"].as_array().unwrap();
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[0]["status"], "approved");
    assert_eq!(actions[1]["status"], "rejected");
    assert_eq!(actions[2]["status"], "approved");

    for (file, expected) in [
        ("spawn-reviewer.json", "pending_approval"),
        ("spawn-helper.json", "pending_approval"),
        ("verdict-v1.json", "pending_approval"),
        ("verdict-v2.json", "approved"),
    ] {
        let body = std::fs::read_to_string(log_dir.join(file)).unwrap();
        assert!(body.contains(expected), "{file}: {body}");
    }

    signal(server_pid, "-TERM");
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await;
}

#[tokio::test]
async fn spawn_file_posts_batch_json_and_renders_batch_results() {
    let fixture = RunFixture::new();
    let subgraph = fixture.root.join("subgraph.yml");
    std::fs::write(
        &subgraph,
        r#"
reason: file reason
tasks:
  - id: researcher
    husky: researcher
    in: Investigate ACP session loading
    depends_on: []
  - id: implementer
    husky: backend
    harness: codex
    model: gpt-6
    in: Implement the connector change
    depends_on: [researcher]
"#,
    )
    .unwrap();
    let subgraph_arg = subgraph.display().to_string();

    let (endpoint, rx, server) =
        mock_http_endpoint(r#"{"status":"spawned","run_id":"run-1","held_downstream":["deploy"]}"#);
    let output = operator_cli(
        &fixture.root,
        &[
            "spawn",
            "--run",
            "run-1",
            "--endpoint",
            &endpoint,
            "--file",
            &subgraph_arg,
            "--reason",
            "CLI reason",
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&output, "zori spawn --file --json");
    let captured = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    server.join().unwrap();
    assert!(
        captured.starts_with("POST /api/runs/run-1/spawn "),
        "{captured}"
    );
    let body: serde_json::Value =
        serde_json::from_str(captured.split_once('\n').unwrap().1).unwrap();
    assert_eq!(body["reason"], "CLI reason");
    assert!(body.get("task").is_none());
    let tasks = body["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0]["id"], "researcher");
    assert_eq!(tasks[0]["in"], "Investigate ACP session loading");
    assert_eq!(tasks[1]["depends_on"], serde_json::json!(["researcher"]));
    let stdout: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        stdout["node_ids"],
        serde_json::json!(["researcher", "implementer"])
    );

    let (endpoint, rx, server) = mock_http_endpoint(
        r#"{"status":"pending_approval","run_id":"run-1","action_id":"act-9","action":{"id":"act-9","held_downstream":["deploy"]}}"#,
    );
    let output = operator_cli(
        &fixture.root,
        &[
            "spawn",
            "--run",
            "run-1",
            "--endpoint",
            &endpoint,
            "--file",
            &subgraph_arg,
        ],
    )
    .await;
    assert_cli_ok(&output, "zori spawn --file");
    let _ = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    server.join().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("proposed nodes: researcher, implementer"),
        "{stdout}"
    );
    assert!(stdout.contains("act-9"), "{stdout}");
    assert!(stdout.contains("held downstream nodes: deploy"), "{stdout}");

    let response = r#"{"status":"rejected","action":{"id":"act-5","tasks":[{"id":"helper"}],"held_downstream":["deploy"]}}"#;
    let (endpoint, rx, server) = mock_http_endpoint(response);
    let output = operator_cli(
        &fixture.root,
        &["runs", "reject", "run-1", "act-5", "--endpoint", &endpoint],
    )
    .await;
    assert_cli_ok(&output, "zori runs reject spawn-batch");
    let _ = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    server.join().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("action 'act-5' rejected"), "{stdout}");
    assert!(!stdout.contains("spawned nodes:"), "{stdout}");
    assert!(!stdout.contains("held downstream nodes:"), "{stdout}");
}

#[tokio::test]
async fn spawn_independent_posts_explicit_empty_after() {
    let fixture = RunFixture::new();
    let (endpoint, rx, server) =
        mock_http_endpoint(r#"{"status":"spawned","run_id":"run-1","node_id":"helper"}"#);
    let output = operator_cli(
        &fixture.root,
        &[
            "spawn",
            "--run",
            "run-1",
            "--endpoint",
            &endpoint,
            "--task",
            "work independently",
            "--independent",
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&output, "zori spawn --independent");
    let captured = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    server.join().unwrap();
    let body: serde_json::Value =
        serde_json::from_str(captured.split_once('\n').unwrap().1).unwrap();
    assert_eq!(body["after"], serde_json::json!([]));
    assert_eq!(body["task"], "work independently");

    let (endpoint, rx, server) =
        mock_http_endpoint(r#"{"status":"spawned","run_id":"run-1","node_id":"child"}"#);
    let output = operator_cli(
        &fixture.root,
        &[
            "spawn",
            "--run",
            "run-1",
            "--endpoint",
            &endpoint,
            "--task",
            "legacy implicit child",
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&output, "zori spawn legacy implicit dependency");
    let captured = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    server.join().unwrap();
    let body: serde_json::Value =
        serde_json::from_str(captured.split_once('\n').unwrap().1).unwrap();
    assert!(body.get("after").is_none(), "{body}");
}

#[tokio::test]
async fn spawn_rejects_invalid_flag_combinations_and_bad_batch_files() {
    let fixture = RunFixture::new();
    for args in [
        vec!["spawn", "--file", "x.yml", "--task", "hello"],
        vec!["spawn", "--file", "x.yml", "--task-file", "task.txt"],
        vec!["spawn", "--file", "x.yml", "--id", "node"],
        vec!["spawn", "--file", "x.yml", "--husky", "backend"],
        vec!["spawn", "--file", "x.yml", "--harness", "codex"],
        vec!["spawn", "--file", "x.yml", "--model", "gpt-6"],
        vec!["spawn", "--file", "x.yml", "--out", "result"],
        vec!["spawn", "--file", "x.yml", "--after", "self"],
        vec!["spawn", "--file", "x.yml", "--reviews", "self"],
        vec!["spawn", "--file", "x.yml", "--independent"],
        vec!["spawn", "--file", "x.yml", "--skill", "zori-team"],
        vec!["spawn", "--file", "x.yml", "--permission-mode", "plan"],
        vec![
            "spawn",
            "--task",
            "hello",
            "--after",
            "self",
            "--independent",
        ],
    ] {
        let output = operator_cli(&fixture.root, &args).await;
        assert!(
            !output.status.success(),
            "{} unexpectedly succeeded",
            args.join(" ")
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("cannot be used with"),
            "{}: {stderr}",
            args.join(" ")
        );
    }

    let bad = fixture.root.join("bad-subgraph.yml");
    std::fs::write(
        &bad,
        "tasks:\n  - id: helper\n    in: test\n    env:\n      TOKEN: secret\n",
    )
    .unwrap();
    let bad_arg = bad.display().to_string();
    let output = operator_cli(
        &fixture.root,
        &[
            "spawn",
            "--run",
            "run-1",
            "--endpoint",
            "http://127.0.0.1:1",
            "--file",
            &bad_arg,
        ],
    )
    .await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unsupported field 'env'"), "{stderr}");
    assert!(!stderr.contains("error sending request"), "{stderr}");
}

#[tokio::test]
async fn runs_actions_renders_spawn_batch_details() {
    let fixture = RunFixture::new();
    let response = r#"[{"id":"act-4","status":"pending","requested_by":"planner","reason":"split implementation","kind":"spawn-batch","depth":1,"tasks":[{"id":"researcher","husky":"researcher","depends_on":[]},{"id":"implementer","harness":"codex","model":"gpt-6","depends_on":["researcher"]},{"id":"reviewer","husky":"reviewer","depends_on":["implementer"],"reviews":"implementer"}],"held_downstream":["deploy"]}]"#;
    let (endpoint, rx, server) = mock_http_endpoint(response);
    let output = operator_cli(
        &fixture.root,
        &["runs", "actions", "run-1", "--endpoint", &endpoint],
    )
    .await;
    assert_cli_ok(&output, "zori runs actions spawn-batch");
    let captured = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    server.join().unwrap();
    assert!(
        captured.starts_with("GET /api/runs/run-1/actions "),
        "{captured}"
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("spawn-batch"), "{stdout}");
    assert!(stdout.contains("proposed nodes: 3"), "{stdout}");
    assert!(
        stdout.contains("researcher (husky=researcher): independent"),
        "{stdout}"
    );
    assert!(
        stdout.contains("implementer (harness=codex model=gpt-6): depends_on=researcher"),
        "{stdout}"
    );
    assert!(
        stdout.contains("reviewer (husky=reviewer): depends_on=implementer reviews=implementer"),
        "{stdout}"
    );
    assert!(stdout.contains("holds downstream: deploy"), "{stdout}");
}

#[tokio::test]
async fn runs_approve_renders_committed_batch_nodes_and_holds() {
    let fixture = RunFixture::new();
    let response = r#"{"status":"approved","node_ids":["researcher","implementer"],"action":{"id":"act-4","held_downstream":["deploy"]}}"#;
    let (endpoint, rx, server) = mock_http_endpoint(response);
    let output = operator_cli(
        &fixture.root,
        &["runs", "approve", "run-1", "act-4", "--endpoint", &endpoint],
    )
    .await;
    assert_cli_ok(&output, "zori runs approve spawn-batch");
    let captured = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    server.join().unwrap();
    assert!(
        captured.starts_with("POST /api/runs/run-1/actions/act-4/approve "),
        "{captured}"
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("action 'act-4' approved"), "{stdout}");
    assert!(
        stdout.contains("spawned nodes: researcher, implementer"),
        "{stdout}"
    );
    assert!(stdout.contains("held downstream nodes: deploy"), "{stdout}");
}

#[tokio::test]
async fn orchestration_cli_planner_batch_end_to_end_with_live_ui() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("runs");
    let flows_root = fixture.root.join("flows");
    let home = fixture.root.join("home");
    let log_dir = fixture.root.join("logs");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&log_dir).unwrap();

    let script_path = fixture.root.join("planner-agent.sh");
    let script = r#"#!/bin/sh
set -eu
log=__LOGDIR__
bin=${ZORI_BIN_UNDER_TEST:?missing zori binary path}
node=${ZORI_NODE_ID:?missing node id}
case "$node" in
  planner)
    cat > "$log/planner-prompt.txt"
    cat > "$ZORI_TASK_WORK/bad.yml" <<'YAML'
tasks:
  - id: ok-node
    harness: echo
    in: fine
  - id: broken-node
    harness: echo
    in: references missing dep
    depends_on: [does-not-exist]
YAML
    if "$bin" spawn --file "$ZORI_TASK_WORK/bad.yml" --json > "$log/bad-batch.out" 2> "$log/bad-batch.err"; then
      echo "expected invalid batch to fail" >&2
      exit 41
    fi
    cat > "$ZORI_TASK_WORK/subgraph.yml" <<'YAML'
reason: file reason overridden by cli
tasks:
  - id: researcher
    harness: echo
    in: research findings
    depends_on: []
  - id: implementer
    harness: agent
    in: implement scoped change
    depends_on: [researcher]
  - id: reviewer
    harness: agent
    in: review implementer
    depends_on: [implementer]
    reviews: implementer
  - id: ship
    harness: agent
    in: ship after review
    depends_on: [implementer]
YAML
    "$bin" spawn --file "$ZORI_TASK_WORK/subgraph.yml" \
      --reason "delegate scoped subgraph" --json \
      > "$log/spawn-batch.json"
    while [ ! -f "$log/release-planner" ]; do
      sleep 0.05
    done
    printf 'planner delegated subgraph\n'
    ;;
  implementer)
    cat >/dev/null
    printf 'implementer done\n'
    ;;
  reviewer)
    cat >/dev/null
    "$bin" verdict approve --summary "verified in batch" --json > "$log/verdict.json"
    printf 'reviewer approved\n'
    ;;
  ship)
    cat >/dev/null
    printf 'shipped after review\n'
    ;;
  wrap-up)
    cat >/dev/null
    printf 'wrap-up complete\n'
    ;;
  *)
    cat >/dev/null
    printf 'unexpected node %s\n' "$node" >&2
    exit 42
    ;;
esac
"#;
    std::fs::write(
        &script_path,
        script.replace("__LOGDIR__", &log_dir.display().to_string()),
    )
    .unwrap();

    let flow = fixture.root.join("planner-flow.yml");
    std::fs::write(
        &flow,
        format!(
            r#"
name: planner-batch-e2e
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 20
orchestration:
  mode: assisted
  max_nodes: 8
  max_depth: 2
  max_review_rounds: 2
harnesses:
  agent:
    command: [sh, "{script}"]
    prompt_via: stdin
tasks:
  - {{id: planner, husky: planner, harness: agent, in: decompose scoped work, workspace: task}}
  - {{id: wrap-up, harness: agent, in: summarize run, depends_on: [planner], workspace: task}}
"#,
            script = script_path.display()
        ),
    )
    .unwrap();

    let port = free_port();
    let endpoint = format!("http://127.0.0.1:{port}");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(command);
    command
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .env("ZORI_BIN_UNDER_TEST", env!("CARGO_BIN_EXE_zori"))
        .env_remove("ZORI_AUTH_PASSWORD")
        .env_remove("ZORI_AUTH_PASSWORD_HASH")
        .env_remove("ZORI_AUTH_TOKEN")
        .env_remove("ZORI_AUTH_SESSION_SECRET")
        .arg("ui")
        .arg(&flow)
        .arg("--bind")
        .arg(format!("127.0.0.1:{port}"))
        .arg("--runs-root")
        .arg(&runs_root)
        .arg("--flows-root")
        .arg(&flows_root)
        .arg("--no-auth")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().unwrap();
    let server_pid = child.id().unwrap();

    let (run_dir, queued) = wait_for_state(&runs_root, "queued spawn-batch action", |state| {
        state["nodes"]["planner"]["status"] == "running"
            && state["pending_actions"]
                .as_array()
                .is_some_and(|actions| actions.len() == 1)
    })
    .await;
    let run_id = run_dir.file_name().unwrap().to_str().unwrap().to_string();
    assert_eq!(queued["pending_actions"][0]["id"], "act-1");
    assert_eq!(queued["pending_actions"][0]["kind"], "spawn-batch");
    assert_eq!(
        queued["pending_actions"][0]["reason"],
        "delegate scoped subgraph"
    );
    assert_eq!(queued["pending_actions"][0]["depth"], 1);
    assert_eq!(
        queued["pending_actions"][0]["held_downstream"],
        serde_json::json!(["ship"])
    );
    // Invalid batch before the valid one must have committed nothing.
    assert!(queued["nodes"].get("ok-node").is_none());
    assert!(queued["nodes"].get("broken-node").is_none());

    let actions_out = operator_cli(
        &fixture.root,
        &["runs", "actions", &run_id, "--endpoint", &endpoint],
    )
    .await;
    assert_cli_ok(&actions_out, "zori runs actions");
    let actions_text = String::from_utf8(actions_out.stdout).unwrap();
    assert!(actions_text.contains("spawn-batch"), "{actions_text}");
    assert!(actions_text.contains("proposed nodes: 4"), "{actions_text}");
    assert!(
        actions_text.contains("researcher (harness=echo): independent"),
        "{actions_text}"
    );
    assert!(
        actions_text.contains("reviews=implementer"),
        "{actions_text}"
    );
    assert!(
        actions_text.contains("holds downstream: ship"),
        "{actions_text}"
    );

    let approved = operator_cli(
        &fixture.root,
        &[
            "runs",
            "approve",
            &run_id,
            "act-1",
            "--endpoint",
            &endpoint,
            "--json",
        ],
    )
    .await;
    assert_cli_ok(&approved, "zori runs approve act-1");
    let approved_json: serde_json::Value = serde_json::from_slice(&approved.stdout).unwrap();
    assert_eq!(approved_json["status"], "approved");
    assert_eq!(
        approved_json["node_ids"],
        serde_json::json!(["researcher", "implementer", "reviewer", "ship"])
    );

    // Independent helper must run and finish while planner is still running.
    let (_, mid_state) = wait_for_state(&runs_root, "independent researcher done", |state| {
        state["nodes"]["researcher"]["status"] == "done"
    })
    .await;
    assert_eq!(mid_state["nodes"]["planner"]["status"], "running");

    std::fs::write(log_dir.join("release-planner"), "go").unwrap();

    let (_, final_state) = wait_for_state(&runs_root, "completed batch run", |state| {
        state["status"] == "completed"
    })
    .await;
    let nodes = &final_state["nodes"];
    assert_eq!(nodes["researcher"]["status"], "done");
    assert_eq!(nodes["researcher"]["spawned_by"], "planner");
    assert_eq!(nodes["implementer"]["status"], "done");
    assert_eq!(nodes["reviewer"]["review_verdict"]["verdict"], "approved");
    assert_eq!(nodes["ship"]["status"], "done");
    assert!(
        nodes["ship"]["depends_on"]
            .as_array()
            .unwrap()
            .iter()
            .any(|dep| dep == "reviewer"),
        "same-batch downstream must be rewired behind formal reviewer: {}",
        nodes["ship"]["depends_on"]
    );
    assert_eq!(nodes["wrap-up"]["status"], "done");

    let persisted_flow = std::fs::read_to_string(run_dir.join("flow.yml")).unwrap();
    assert!(
        persisted_flow.contains("id: researcher"),
        "{persisted_flow}"
    );
    assert!(
        persisted_flow.contains("reviews: implementer"),
        "{persisted_flow}"
    );
    assert!(
        persisted_flow.contains("spawned_by: planner"),
        "{persisted_flow}"
    );

    let planner_prompt = std::fs::read_to_string(log_dir.join("planner-prompt.txt")).unwrap();
    assert!(
        planner_prompt.contains("Runtime Subgraph Delegation"),
        "planner husky should attach zori-subplanner: {planner_prompt}"
    );
    assert!(
        planner_prompt.contains("zori spawn --file"),
        "team context should advertise batch spawn: {planner_prompt}"
    );

    let spawn_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(log_dir.join("spawn-batch.json")).unwrap())
            .unwrap();
    assert_eq!(spawn_json["status"], "pending_approval");
    assert_eq!(
        spawn_json["node_ids"],
        serde_json::json!(["researcher", "implementer", "reviewer", "ship"])
    );

    signal(server_pid, "-TERM");
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output()).await;
}

#[test]
fn cli_message_and_messages_live_and_offline_fallback() {
    use std::process::Command;

    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("runs");
    let run_dir = runs_root.join("demo-msg-1");
    std::fs::create_dir_all(&run_dir).unwrap();

    // 1. Live `zori message` and `zori messages` via mock HTTP endpoint.
    let (send_url, send_req, send_handle) = mock_http_endpoint(
        r#"{"message":{"id":"msg-1","from":"alpha","to":"beta","body":"API schema is ready","created_at":1700000001}}"#,
    );
    let out = Command::new(env!("CARGO_BIN_EXE_zori"))
        .args(["message", "beta", "API schema is ready", "--json"])
        .env("ZORI_ENDPOINT", &send_url)
        .env("ZORI_RUN_ID", "demo-msg-1")
        .env("ZORI_NODE_ID", "alpha")
        .env("ZORI_TOKEN", "zori_node_test")
        .output()
        .unwrap();
    send_handle.join().unwrap();
    assert_cli_ok(&out, "zori message --json");
    let raw_send = send_req.recv().unwrap();
    assert!(
        raw_send.starts_with("POST /api/runs/demo-msg-1/messages "),
        "{raw_send}"
    );
    let (_, send_body) = raw_send.split_once('\n').unwrap();
    let parsed_req: serde_json::Value = serde_json::from_str(send_body).unwrap();
    assert_eq!(parsed_req["to"], "beta");
    assert_eq!(parsed_req["body"], "API schema is ready");
    let parsed_out: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed_out["message"]["id"], "msg-1");

    let (list_url, list_req, list_handle) = mock_http_endpoint(
        r#"{"messages":[{"id":"msg-1","from":"alpha","to":"beta","body":"API schema is ready","created_at":1700000001,"read_at":1700000002}]}"#,
    );
    let out = Command::new(env!("CARGO_BIN_EXE_zori"))
        .args(["messages", "--unread", "--mark-read"])
        .env("ZORI_ENDPOINT", &list_url)
        .env("ZORI_RUN_ID", "demo-msg-1")
        .env("ZORI_NODE_ID", "beta")
        .env("ZORI_TOKEN", "zori_node_test")
        .output()
        .unwrap();
    list_handle.join().unwrap();
    assert_cli_ok(&out, "zori messages --unread --mark-read");
    let raw_list = list_req.recv().unwrap();
    assert!(
        raw_list
            .starts_with("GET /api/runs/demo-msg-1/messages?to=beta&unread=true&mark_read=true "),
        "{raw_list}"
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("[msg-1] alpha -> beta (read): API schema is ready"),
        "{stdout}"
    );

    // 2. Offline `zori messages` reads persisted `state.json` from disk.
    let offline_state = serde_json::json!({
        "run_id": "demo-msg-1",
        "flow_name": "demo",
        "is_chat": false,
        "flow_path": run_dir.join("flow.yml"),
        "out_dir": run_dir,
        "status": "completed",
        "levels": [["alpha"], ["beta"]],
        "nodes": {},
        "messages": [
            {
                "id": "msg-1",
                "from": "alpha",
                "to": "beta",
                "body": "Unread note for beta",
                "created_at": 100
            },
            {
                "id": "msg-2",
                "from": "beta",
                "to": "alpha",
                "body": "Read note for alpha",
                "created_at": 101,
                "read_at": 105
            }
        ],
        "created_at": 100,
        "updated_at": 105
    });
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec_pretty(&offline_state).unwrap(),
    )
    .unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_zori"))
        .args([
            "messages",
            "--runs-root",
            runs_root.to_str().unwrap(),
            "--run",
            "demo-msg-1",
            "--node",
            "beta",
            "--unread",
            "--json",
        ])
        .env_remove("ZORI_ENDPOINT")
        .env_remove("ZORI_TOKEN")
        .output()
        .unwrap();
    assert_cli_ok(&out, "offline zori messages --unread --json");
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["messages"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["messages"][0]["id"], "msg-1");

    let out = Command::new(env!("CARGO_BIN_EXE_zori"))
        .args([
            "messages",
            "--runs-root",
            runs_root.to_str().unwrap(),
            "--run",
            "demo-msg-1",
            "--all",
            "--json",
        ])
        .env_remove("ZORI_ENDPOINT")
        .env_remove("ZORI_TOKEN")
        .output()
        .unwrap();
    assert_cli_ok(&out, "offline zori messages --all --json");
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["messages"].as_array().unwrap().len(), 2);

    // Offline `--mark-read` must fail cleanly rather than pretending to mark read.
    let out = Command::new(env!("CARGO_BIN_EXE_zori"))
        .args([
            "messages",
            "--runs-root",
            runs_root.to_str().unwrap(),
            "--run",
            "demo-msg-1",
            "--node",
            "beta",
            "--mark-read",
        ])
        .env_remove("ZORI_ENDPOINT")
        .env_remove("ZORI_TOKEN")
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "expected offline --mark-read to fail"
    );
}

fn write_gc_fixture_state(run_dir: &Path, run_id: &str, status: &str, node_status: Option<&str>) {
    std::fs::create_dir_all(run_dir).unwrap();
    let nodes = match node_status {
        Some(status) => serde_json::json!({
            "work": {
                "status": status,
                "started_at": 100,
                "finished_at": serde_json::Value::Null
            }
        }),
        None => serde_json::json!({}),
    };
    let state = serde_json::json!({
        "run_id": run_id,
        "flow_name": "gc-fixture",
        "is_chat": false,
        "flow_path": run_dir.join("flow.yml"),
        "out_dir": run_dir,
        "status": status,
        "levels": [],
        "nodes": nodes,
        "created_at": 100,
        "updated_at": 100,
        "activity_at": 100
    });
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec_pretty(&state).unwrap(),
    )
    .unwrap();
}

fn make_gc_fixture_old(path: &Path, ts: u64) {
    let meta = std::fs::symlink_metadata(path).unwrap();
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).unwrap() {
            make_gc_fixture_old(&entry.unwrap().path(), ts);
        }
    }
    let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(ts);
    std::fs::File::open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn zori_gc_command(runs_root: &Path, extra: &[&str]) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(command);
    command.arg("gc");
    command
        .arg("--runs-root")
        .arg(runs_root)
        .arg("--min-age-secs")
        .arg("60")
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.output().unwrap()
}

fn cli_git(repo: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_gc_branch_repo(repo: &Path, branch: &str) {
    std::fs::create_dir_all(repo).unwrap();
    cli_git(repo, &["init", "-q"]);
    cli_git(repo, &["config", "user.email", "zori@example.test"]);
    cli_git(repo, &["config", "user.name", "Zori Test"]);
    std::fs::write(repo.join("file.txt"), "base").unwrap();
    cli_git(repo, &["add", "file.txt"]);
    cli_git(repo, &["commit", "-qm", "base"]);
    cli_git(repo, &["branch", branch]);
    make_gc_fixture_old(&repo.join(".git"), 100);
}

fn gc_branch_exists(repo: &Path, branch: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .status()
        .unwrap()
        .success()
}

#[test]
fn gc_branch_apply_ignores_inherited_git_dir() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("runs");
    let run_id = "git-env-run-1";
    let branch = format!("zori/{run_id}/task");
    let run = runs_root.join(run_id);
    write_gc_fixture_state(&run, run_id, "completed", None);
    let repo_a = fixture.root.join("repo-a");
    let repo_b = fixture.root.join("repo-b");
    init_gc_branch_repo(&repo_a, &branch);
    init_gc_branch_repo(&repo_b, &branch);
    let task_dir = run.join("tasks/task");
    std::fs::create_dir_all(&task_dir).unwrap();
    std::fs::write(
        task_dir.join("worktree.json"),
        format!(
            r#"{{"mode":"worktree","repo_root":"{}","base_commit":"x","branch":"{}","path":"{}","fallback":null}}"#,
            repo_a.display(),
            branch,
            run.join("worktrees/task").display()
        ),
    )
    .unwrap();
    make_gc_fixture_old(&run, 100);

    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(command);
    command
        .arg("gc")
        .arg("--runs-root")
        .arg(&runs_root)
        .arg("--min-age-secs")
        .arg("60")
        .args(["--kind", "branch", "--apply", "--yes", "--json"])
        .env("GIT_DIR", repo_b.join(".git"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = command.output().unwrap();
    assert_cli_ok(&out, "gc branch apply with inherited GIT_DIR");
    assert!(
        !gc_branch_exists(&repo_a, &branch),
        "zori branch in the provenance repository was not deleted"
    );
    assert!(
        gc_branch_exists(&repo_b, &branch),
        "inherited GIT_DIR redirected deletion into an unrelated repository"
    );
}

#[test]
fn gc_dry_run_apply_confirmation_and_json_are_safe_by_default() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("runs");
    let old_run = runs_root.join("old-run-1");
    let active_run = runs_root.join("active-run-1");
    let user_dir = runs_root.join("user-notes");
    write_gc_fixture_state(&old_run, "old-run-1", "completed", None);
    std::fs::write(old_run.join("artifact.bin"), vec![0; 128]).unwrap();
    write_gc_fixture_state(&active_run, "active-run-1", "running", Some("running"));
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::write(user_dir.join("notes.txt"), "not zori").unwrap();
    make_gc_fixture_old(&old_run, 100);
    make_gc_fixture_old(&active_run, 100);

    let out = zori_gc_command(&runs_root, &["--json"]);
    assert_cli_ok(&out, "gc dry-run --json");
    let dry: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(dry["mode"], "dry-run");
    assert!(dry["totals"]["candidates"].as_u64().unwrap() >= 1);
    assert!(old_run.exists());
    assert!(active_run.exists());
    assert!(user_dir.exists());
    let actions = dry["actions"].as_array().unwrap();
    assert!(actions.iter().any(|action| {
        action["kind"] == "run-dir"
            && action["run_id"] == "old-run-1"
            && action["status"] == "candidate"
    }));
    assert!(actions.iter().any(|action| {
        action["kind"] == "run-dir"
            && action["run_id"] == "active-run-1"
            && action["status"] == "protected"
    }));

    let out = zori_gc_command(&runs_root, &["--json", "--run", "active-run-1"]);
    assert_cli_ok(&out, "gc dry-run --run filter");
    let filtered: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!filtered["actions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|action| { action["run_id"] == "old-run-1" }));

    // Piped stdin is not a confirmation: --apply must fail closed here.
    let out = zori_gc_command(&runs_root, &["--apply", "--json"]);
    assert!(
        !out.status.success(),
        "unconfirmed apply unexpectedly succeeded: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(old_run.exists());

    let out = zori_gc_command(&runs_root, &["--apply", "--yes", "--json"]);
    assert_cli_ok(&out, "gc apply --yes --json");
    let applied: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(applied["mode"], "apply");
    assert!(applied["totals"]["deleted"].as_u64().unwrap() >= 1);
    assert!(!old_run.exists());
    assert!(active_run.exists());
    assert!(user_dir.join("notes.txt").exists());
}

#[tokio::test]
async fn missing_detail_journal_fails_closed_live_and_offline() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("ui-runs");
    let flows_root = fixture.root.join("ui-flows");
    let home = fixture.root.join("home");
    std::fs::create_dir(&home).unwrap();
    let port = free_port();
    let zori_bin = env!("CARGO_BIN_EXE_zori");

    let flow = fixture.root.join("journal-e2e.yml");
    std::fs::write(
        &flow,
        r#"
name: journal-e2e
tasks:
  - {id: a, harness: echo, in: journal strictness probe output}
"#,
    )
    .unwrap();

    let mut ui_cmd = tokio::process::Command::new(zori_bin);
    scrub_agent_runtime_env!(ui_cmd);
    let mut ui = ui_cmd
        .current_dir(&fixture.root)
        .env("HOME", &home)
        .args([
            "ui",
            flow.to_str().unwrap(),
            "--bind",
            &format!("127.0.0.1:{port}"),
            "--runs-root",
            runs_root.to_str().unwrap(),
            "--flows-root",
            flows_root.to_str().unwrap(),
            "--no-auth",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let control_file = runs_root.join(".zori-control.json");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if control_file.is_file() && http_get(port, "/api/runs").is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(control_file.is_file(), "control file was not written");

    let run_cli = |args: &[&str]| -> Output {
        let mut cmd = std::process::Command::new(zori_bin);
        scrub_agent_runtime_env!(cmd);
        cmd.current_dir(&fixture.root)
            .env("HOME", &home)
            .env(artifacts::RUNS_ROOT_ENV, &runs_root)
            .args(args)
            .output()
            .unwrap()
    };

    let runs_out = run_cli(&["runs", "--json"]);
    assert!(
        runs_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&runs_out.stderr)
    );
    let runs: serde_json::Value = serde_json::from_slice(&runs_out.stdout).unwrap();
    let run_id = runs[0]["run_id"].as_str().unwrap().to_string();

    let wait_out = run_cli(&["wait", &run_id, "--timeout", "15", "--json"]);
    assert!(
        wait_out.status.success(),
        "wait failed: stdout={} stderr={}",
        String::from_utf8_lossy(&wait_out.stdout),
        String::from_utf8_lossy(&wait_out.stderr)
    );

    // Wait until the terminal snapshot is persisted with the detail payload
    // offloaded into the journal (compact state.json keeps metadata only).
    let run_dir = runs_root.join(&run_id);
    let state_path = run_dir.join("state.json");
    let journal = run_dir.join("tasks/a/activity.jsonl");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let offloaded = loop {
        let shape = (|| {
            let raw = std::fs::read_to_string(&state_path).ok()?;
            let state: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let node = &state["nodes"]["a"];
            let detail = node["detail"].as_object()?;
            if detail["output_bytes"].as_u64().unwrap_or(0) > 0
                && node["output"].as_str().unwrap_or("x").is_empty()
                && journal.is_file()
            {
                return Some(());
            }
            None
        })();
        if shape.is_some() {
            break true;
        }
        if tokio::time::Instant::now() >= deadline {
            break false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        offloaded,
        "terminal echo detail must be journal-offloaded in state.json"
    );

    // Baseline: both reads succeed through the live server while the journal
    // is intact.
    for args in [
        vec!["runs", "show", &run_id, "--json"],
        vec!["output", "a", "--run", &run_id, "--json"],
    ] {
        let out = run_cli(&args);
        assert!(
            out.status.success(),
            "baseline {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    std::fs::remove_file(&journal).unwrap();

    // 1. Live path: the auto-discovered server answers HTTP 500 for strict
    // hydration. The CLI must surface that storage failure instead of falling
    // back to a best-effort disk reread that fabricates empty payloads.
    for args in [
        vec!["runs", "show", &run_id, "--json"],
        vec!["output", "a", "--run", &run_id, "--json"],
    ] {
        let out = run_cli(&args);
        assert!(
            !out.status.success(),
            "live {args:?} unexpectedly succeeded with fabricated detail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("HTTP 500"),
            "live {args:?} must surface the server storage error, not a disk fallback: {stderr}"
        );
        assert!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).is_err(),
            "live {args:?} must not emit a payload-looking JSON document on failure"
        );
    }

    // 2. Offline path: with the server stopped the same strict contract
    // applies to the disk fallback itself.
    ui.kill().await.unwrap();
    std::fs::remove_file(&control_file).unwrap();
    for args in [
        vec!["runs", "show", &run_id, "--json"],
        vec!["output", "a", "--run", &run_id, "--json"],
    ] {
        let out = run_cli(&args);
        assert!(
            !out.status.success(),
            "offline {args:?} unexpectedly succeeded with fabricated detail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("activity.jsonl"),
            "offline {args:?} error must name the missing journal: {stderr}"
        );
        assert!(
            serde_json::from_slice::<serde_json::Value>(&out.stdout).is_err(),
            "offline {args:?} must not emit a payload-looking JSON document on failure"
        );
    }
}

#[tokio::test]
async fn gc_after_real_worktree_run_has_no_phantom_readme_worktree() {
    let fixture = RunFixture::new();
    // `zori run` uses the process cwd as the workspace root; a real git
    // repository exercises the default worktree layout end to end, including
    // the `worktrees/README.md` cleanup note zori itself writes.
    cli_git(&fixture.root, &["init", "-q"]);
    cli_git(
        &fixture.root,
        &["config", "user.email", "zori@example.test"],
    );
    cli_git(&fixture.root, &["config", "user.name", "Zori Test"]);
    std::fs::write(fixture.root.join("seed.txt"), "seed\n").unwrap();
    cli_git(&fixture.root, &["add", "seed.txt"]);
    cli_git(&fixture.root, &["commit", "-qm", "seed"]);

    let yaml = r#"
name: gc-worktree-e2e
tasks:
  - {id: a, harness: echo, in: gc worktree probe}
"#;
    let run = fixture.run(yaml, &[]).await;
    assert!(
        run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let run_dir = fixture.run_dir();
    let run_id = run_dir.file_name().unwrap().to_str().unwrap().to_string();
    assert!(
        run_dir.join("worktrees/README.md").is_file(),
        "a real worktree run must write the cleanup note"
    );

    let mut gc_cmd = std::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(gc_cmd);
    let out = gc_cmd
        .arg("gc")
        .arg("--runs-root")
        .arg(fixture.root.join("runs"))
        .args(["--min-age-secs", "0", "--run", &run_id, "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_cli_ok(&out, "gc dry-run after worktree run");
    let dry: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let actions = dry["actions"].as_array().unwrap();
    assert!(
        !actions.iter().any(|action| action["id"]
            .as_str()
            .is_some_and(|id| id.contains("README"))),
        "README.md must never be inventoried as a worktree or branch: {actions:?}"
    );
    let run_dir_action = actions
        .iter()
        .find(|action| action["kind"] == "run-dir")
        .expect("a run-dir action must exist");
    assert_eq!(
        run_dir_action["status"],
        "candidate",
        "the terminal run-dir must be a deletion candidate, not permanently protected: {}",
        serde_json::to_string_pretty(run_dir_action).unwrap()
    );

    // The candidate must actually apply cleanly end to end.
    let mut apply_cmd = std::process::Command::new(env!("CARGO_BIN_EXE_zori"));
    scrub_agent_runtime_env!(apply_cmd);
    let out = apply_cmd
        .arg("gc")
        .arg("--runs-root")
        .arg(fixture.root.join("runs"))
        .args([
            "--min-age-secs",
            "0",
            "--run",
            &run_id,
            "--apply",
            "--yes",
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_cli_ok(&out, "gc apply after worktree run");
    assert!(
        !run_dir.exists(),
        "apply must remove the terminal worktree run dir"
    );
}

#[test]
fn gc_missing_runs_root_is_a_clean_error() {
    let fixture = RunFixture::new();
    let missing = fixture.root.join("missing-runs");
    let out = zori_gc_command(&missing, &["--json"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("does not exist") || stderr.contains("not readable"),
        "{stderr}"
    );
}

/// Full end-to-end Crew integration test using the real `zori` binary:
/// 1. Starts a real `zori ui` on an ephemeral loopback port with an isolated `--runs-root`.
/// 2. Creates a Crew with 2 scripted agents (`alice` and `bob`) sharing a real Git repo cwd.
/// 3. Operator sends message via `zori crew send --to alice`.
/// 4. `alice` publishes a file via `zori crew publish`, modifies a tracked file (`changes.diff`),
///    and consults `bob` via `zori crew say --to bob --ask`.
/// 5. `bob` receives `alice`'s artifacts, reads them via `zori crew artifact`, and replies.
/// 6. `alice` is automatically resumed (`ask-resume`) with `bob`'s reply and publishes the final result.
/// 7. Verifies `zori crew members`, `zori crew history`, `zori crew artifacts`, `zori crew artifact`,
///    `zori crew pause/resume`, `zori gc` protection, and graceful shutdown + offline CLI fallback!
#[cfg(unix)]
#[tokio::test]
async fn crew_cli_end_to_end_ask_reply_resume_and_restart() {
    let fixture = RunFixture::new();
    let runs_root = fixture.root.join("runs");
    let flows_root = fixture.root.join("flows");
    let home = fixture.root.join("home");
    let repo = fixture.root.join("repo");
    std::fs::create_dir_all(&runs_root).unwrap();
    std::fs::create_dir_all(&flows_root).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();

    // Initialize a Git repo in `repo` so `changes.diff` is captured non-invasively.
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "crew@example.com"][..],
        &["config", "user.name", "Crew Test"][..],
    ] {
        let o = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(o.status.success());
    }
    std::fs::write(repo.join("app.txt"), "base-line\n").unwrap();
    let o = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["add", "."])
        .output()
        .unwrap();
    assert!(o.status.success());
    let o = std::process::Command::new("git")
        .current_dir(&repo)
        .args(["commit", "-q", "-m", "init"])
        .output()
        .unwrap();
    assert!(o.status.success());

    let zori_bin = env!("CARGO_BIN_EXE_zori");

    // Scripted harness for `alice` and `bob` that executes the REAL `zori crew` CLI!
    // Uses a counter file to distinguish alice's turn 1 (ask bob) vs turn 2 (ask-resume).
    let state_marker = fixture.root.join("alice-turn");
    let harness_script = format!(
        r#"#!/bin/sh
set -eu
PROMPT=$(cat)
ZORI="{zori_bin}"
if [ "$ZORI_NODE_ID" = "alice" ]; then
  if [ ! -f "{marker}" ]; then
    touch "{marker}"
    echo "design-spec-from-alice" > "$ZORI_TASK_DIR/spec.md"
    "$ZORI" crew publish "$ZORI_TASK_DIR/spec.md" --kind document --description "Alice spec" >/dev/null
    echo "alice-edit" >> app.txt
    "$ZORI" crew say --to bob --ask "Bob, please inspect my spec and diff" >/dev/null
    echo "Alice asked Bob and is waiting."
  else
    if printf '%s' "$PROMPT" | grep -q 'BOB_VERIFIED'; then
      echo "ALICE_FINAL_WITH_BOB_REPLY"
    else
      echo "ALICE_FINAL_MISSING_BOB_REPLY"
    fi
  fi
elif [ "$ZORI_NODE_ID" = "bob" ]; then
  SPEC_ID=$("$ZORI" crew artifacts --member alice --json | sed -n 's/.*"id": "\([^"]*\)".*/\1/p' | head -n 1)
  SPEC_BODY=""
  if [ -n "$SPEC_ID" ]; then
    SPEC_BODY=$("$ZORI" crew artifact "$SPEC_ID" 2>/dev/null || true)
  fi
  echo "BOB_VERIFIED: $SPEC_BODY"
fi
"#,
        zori_bin = zori_bin,
        marker = state_marker.display(),
    );
    let script_path = fixture.root.join("fake-crew-agent.sh");
    std::fs::write(&script_path, &harness_script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // Boot `zori ui --no-auth` on an ephemeral port.
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let bind_addr = probe.local_addr().unwrap();
    drop(probe);
    let endpoint = format!("http://{bind_addr}");

    let spawn_ui = || {
        let mut cmd = tokio::process::Command::new(zori_bin);
        scrub_agent_runtime_env!(cmd);
        cmd.current_dir(&fixture.root)
            .env("HOME", &home)
            .env_remove("ZORI_AUTH_PASSWORD")
            .env_remove("ZORI_AUTH_TOKEN")
            .args([
                "ui",
                "--no-auth",
                "--bind",
                &bind_addr.to_string(),
                "--runs-root",
                runs_root.to_str().unwrap(),
                "--flows-root",
                flows_root.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };

    let mut ui = spawn_ui();
    let control_file = runs_root.join(".zori-control.json");
    for _ in 0..100 {
        if control_file.is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(control_file.is_file(), "zori ui did not start in time");

    // Create the Crew via HTTP POST /api/crews.
    let create_payload = serde_json::json!({
        "name": "cli-e2e-crew",
        "cwd": repo,
        "harnesses": {
            "scripted": {
                "command": [script_path.to_str().unwrap()],
                "prompt_via": "stdin"
            }
        },
        "tasks": [
            {
                "id": "alice",
                "role": "Architect",
                "harness": "scripted",
                "in": ""
            },
            {
                "id": "bob",
                "role": "Reviewer",
                "harness": "scripted",
                "read_only": true,
                "in": ""
            }
        ]
    });
    let agent = ureq::Agent::new_with_defaults();
    let mut create_resp = agent
        .post(&format!("{endpoint}/api/crews"))
        .header("Content-Type", "application/json")
        .send(serde_json::to_string(&create_payload).unwrap())
        .unwrap();
    assert_eq!(create_resp.status().as_u16(), 201);
    let created: serde_json::Value =
        serde_json::from_str(&create_resp.body_mut().read_to_string().unwrap()).unwrap();
    let run_id = created["run_id"].as_str().unwrap().to_string();

    let run_cli = |args: &[&str]| -> std::process::Output {
        let mut cmd = std::process::Command::new(zori_bin);
        scrub_agent_runtime_env!(cmd);
        cmd.current_dir(&fixture.root)
            .env("HOME", &home)
            .env(artifacts::RUNS_ROOT_ENV, &runs_root)
            .args(args)
            .output()
            .unwrap()
    };

    // 1. Send operator message via `zori crew send --to alice`.
    let send_out = run_cli(&[
        "crew",
        "send",
        "--run",
        &run_id,
        "--to",
        "alice",
        "--json",
        "Design and verify feature X",
    ]);
    assert_cli_ok(&send_out, "zori crew send");

    // 2. Wait for the full `user -> alice -> ask bob -> reply -> ask-resume alice -> result` chain!
    let mut chain_completed = false;
    for _ in 0..200 {
        let hist_out = run_cli(&["crew", "history", "--run", &run_id, "--json"]);
        if hist_out.status.success() {
            let val: serde_json::Value = serde_json::from_slice(&hist_out.stdout).unwrap();
            let msgs = val["messages"].as_array().unwrap();
            if msgs.iter().any(|m| {
                m["author"] == "alice"
                    && m["kind"] == "result"
                    && m["body"]
                        .as_str()
                        .unwrap_or("")
                        .contains("ALICE_FINAL_WITH_BOB_REPLY")
            }) {
                chain_completed = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        chain_completed,
        "full user -> alice -> ask bob -> reply -> resume alice chain did not complete"
    );

    // Verify all messages and artifacts produced!
    let hist_out = run_cli(&["crew", "history", "--run", &run_id, "--json"]);
    assert_cli_ok(&hist_out, "zori crew history");
    let hist: serde_json::Value = serde_json::from_slice(&hist_out.stdout).unwrap();
    let msgs = hist["messages"].as_array().unwrap();
    assert!(msgs
        .iter()
        .any(|m| m["kind"] == "user" && m["author"] == "user"));
    assert!(msgs
        .iter()
        .any(|m| m["kind"] == "ask" && m["author"] == "alice"));
    assert!(msgs.iter().any(|m| {
        m["kind"] == "reply"
            && m["author"] == "bob"
            && m["body"].as_str().unwrap_or("").contains("BOB_VERIFIED")
    }));
    let final_msg = msgs
        .iter()
        .find(|m| m["author"] == "alice" && m["kind"] == "result")
        .unwrap();
    // The final turn's prompt is much longer in worktree mode and the chat body
    // is intentionally truncated; the harness itself only emits the success
    // marker when Bob's reply was present in that resumed prompt.
    assert_eq!(
        final_msg["body"].as_str(),
        Some("ALICE_FINAL_WITH_BOB_REPLY")
    );

    // Verify `zori crew members`, `zori crew artifacts`, `zori crew artifact <id>`.
    let mem_out = run_cli(&["crew", "members", "--run", &run_id, "--json"]);
    assert_cli_ok(&mem_out, "zori crew members");
    let mem_json: serde_json::Value = serde_json::from_slice(&mem_out.stdout).unwrap();
    assert_eq!(mem_json["members"].as_array().unwrap().len(), 2);

    let arts_out = run_cli(&["crew", "artifacts", "--run", &run_id, "--json"]);
    assert_cli_ok(&arts_out, "zori crew artifacts");
    let arts_json: serde_json::Value = serde_json::from_slice(&arts_out.stdout).unwrap();
    let arts = arts_json["artifacts"].as_array().unwrap();
    assert!(arts
        .iter()
        .any(|a| a["name"] == "spec.md" && a["member"] == "alice"));
    assert!(arts
        .iter()
        .any(|a| a["name"] == "changes.diff" && a["member"] == "alice"));
    assert!(arts.iter().any(|a| a["name"] == "output.md"));

    let diff_id = arts.iter().find(|a| a["name"] == "changes.diff").unwrap()["id"]
        .as_str()
        .unwrap();
    let diff_out = run_cli(&["crew", "artifact", diff_id, "--run", &run_id]);
    assert_cli_ok(&diff_out, "zori crew artifact changes.diff");
    let diff_text = String::from_utf8_lossy(&diff_out.stdout);
    assert!(diff_text.contains("alice-edit"), "{diff_text}");

    // Verify `zori crew pause` and `zori crew resume`.
    let pause_out = run_cli(&["crew", "pause", "--run", &run_id, "--json"]);
    assert_cli_ok(&pause_out, "zori crew pause");
    let pause_json: serde_json::Value = serde_json::from_slice(&pause_out.stdout).unwrap();
    assert_eq!(pause_json["auto_paused"], true);

    let resume_out = run_cli(&["crew", "resume", "--run", &run_id, "--json"]);
    assert_cli_ok(&resume_out, "zori crew resume");
    let resume_json: serde_json::Value = serde_json::from_slice(&resume_out.stdout).unwrap();
    assert_eq!(resume_json["auto_paused"], false);

    // Verify `zori gc` protects the Crew run!
    let gc_out = run_cli(&[
        "gc",
        "--runs-root",
        runs_root.to_str().unwrap(),
        "--min-age-secs",
        "0",
        "--json",
    ]);
    assert_cli_ok(&gc_out, "zori gc dry-run");
    let gc_json: serde_json::Value = serde_json::from_slice(&gc_out.stdout).unwrap();
    assert_eq!(gc_json["totals"]["candidates"], 0);
    let gc_run = gc_json["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == run_id)
        .unwrap();
    assert!(gc_run["protections"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p == "crew-run-protected"));

    // Gracefully stop `zori ui`, verify offline disk fallback works, then restart `zori ui` and verify history persists!
    signal(ui.id().unwrap(), "-TERM");
    let _ = tokio::time::timeout(Duration::from_secs(10), ui.wait()).await;

    let offline_hist = run_cli(&["crew", "history", "--run", &run_id, "--json"]);
    assert_cli_ok(&offline_hist, "offline zori crew history");
    let off_json: serde_json::Value = serde_json::from_slice(&offline_hist.stdout).unwrap();
    assert!(off_json["messages"].as_array().unwrap().len() >= 4);

    // Restart `zori ui` on the same `--runs-root` and confirm Crew reloads live!
    let mut ui2 = spawn_ui();
    for _ in 0..100 {
        if control_file.is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        control_file.is_file(),
        "restarted zori ui did not start in time"
    );

    let live_mem = run_cli(&["crew", "members", "--run", &run_id, "--json"]);
    assert_cli_ok(&live_mem, "restarted zori crew members");
    let live_mem_json: serde_json::Value = serde_json::from_slice(&live_mem.stdout).unwrap();
    assert_eq!(live_mem_json["members"].as_array().unwrap().len(), 2);
    assert!(live_mem_json["messages_count"].as_u64().unwrap() >= 4);

    signal(ui2.id().unwrap(), "-TERM");
    let _ = tokio::time::timeout(Duration::from_secs(10), ui2.wait()).await;
}
