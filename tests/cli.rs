#![cfg(unix)]

use std::path::PathBuf;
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

fn assert_cli_ok(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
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
    let text = std::fs::read_to_string(dir.join("state.json")).ok()?;
    let state = serde_json::from_str(&text).ok()?;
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
