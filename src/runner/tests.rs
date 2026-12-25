use super::*;
use crate::config::{Flow, HarnessOverride, PermissionMode, PromptVia, Task};
use std::collections::BTreeMap;

/// An isolated runs root per test call: runner tests must never litter
/// `zori-runs/` into the repo cwd (they visibly did before artifacts
/// gained an injectable root).
fn test_runs_root() -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "zori-runner-test-{}-{}",
        std::process::id(),
        artifacts::new_run_id("t")
    ));
    std::fs::create_dir_all(&d).expect("test runs root");
    d
}

async fn run_fixture(flow: &Flow, root: &Path) -> crate::state::RunState {
    run_fixture_with_inputs(flow, root, &[]).await
}

async fn run_fixture_with_inputs(
    flow: &Flow,
    root: &Path,
    inputs: &[(String, String)],
) -> crate::state::RunState {
    let plan = plan(flow).expect("plan");
    let wanted = artifacts::new_run_id(&flow.name);
    let (dir, id) = artifacts::reserve_run_dir(root, &wanted).expect("reserve run dir");
    let tasks = flow
        .tasks
        .iter()
        .map(|t| {
            (
                t.id.clone(),
                t.harness.clone(),
                t.model.clone(),
                t.optional,
                t.depends_on.clone(),
            )
        })
        .collect::<Vec<_>>();
    let emitter = Emitter::new(crate::state::RunState::new(
        id,
        flow.name.clone(),
        "test.yml".into(),
        Some(dir.clone()),
        plan.levels.clone(),
        &tasks,
    ));
    let tracked = TrackedRun::new(
        flow.clone(),
        plan,
        inputs,
        dir.clone(),
        dir.join("sessions"),
    )
    .expect("tracked run")
    .with_unattended(true);
    tracked.run_all(&emitter).await;
    emitter.snapshot()
}

/// A minimal Task shell for unit tests; fields get filled per test.
fn plain_task(id: &str) -> Task {
    Task {
        role: None,
        read_only: false,
        husky: None,
        view: None,
        skills: vec![],
        watchdog: None,
        id: id.to_string(),
        harness: "echo".into(),
        model: None,
        in_field: String::new(),
        out: None,
        depends_on: vec![],
        allow_missing: vec![],
        failover: None,
        cwd: None,
        env: BTreeMap::new(),
        args: vec![],
        timeout_secs: None,
        spawned_by: None,
        reviews: None,
        continues: None,
        optional: false,
        pos: None,
        workspace: Some(Workspace::Task),
        permission_mode: None,
        check: None,
        condition: None,
        arm: None,
        runs: vec![],
        run_conditions: BTreeMap::new(),
        check_repeats: None,
        chat: None,
        team_context: None,
    }
}

#[test]
fn effective_permission_mode_matches_execution_precedence() {
    let mut flow = sh_flow("perm-precedence", "caller", "true");
    flow.permission_mode = Some(PermissionMode::Plan);
    let mut task = plain_task("caller");
    task.harness = "opencode".into();
    task.args = vec!["--auto=false".to_string()];
    assert_eq!(
        effective_permission_mode(&flow, &task),
        Some(PermissionMode::Default),
        "legacy --auto=false sits between the explicit task mode and flow default"
    );
    task.permission_mode = Some(PermissionMode::AcceptEdits);
    assert_eq!(
        effective_permission_mode(&flow, &task),
        Some(PermissionMode::AcceptEdits),
        "an explicit semantic task mode wins over legacy args"
    );
    task.permission_mode = None;
    task.args.clear();
    assert_eq!(
        effective_permission_mode(&flow, &task),
        Some(PermissionMode::Plan),
        "the flow default is the final configured fallback"
    );
}

/// A flow of one `sh` task running `script`, prompt fed via stdin.
fn sh_flow(name: &str, task_id: &str, script: &str) -> Flow {
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "shh".to_string(),
        HarnessOverride {
            command: Some(vec!["sh".to_string(), "-c".to_string(), script.to_string()]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: name.to_string(),
        cwd: None,
        default_timeout_secs: Some(20),
        max_parallel: None,
        permission_mode: None,
        inputs: BTreeMap::new(),
        harnesses,
        tasks: vec![Task {
            role: None,
            read_only: false,
            husky: None,
            view: None,
            skills: vec![],
            watchdog: None,
            id: task_id.to_string(),
            harness: "shh".to_string(),
            model: None,
            in_field: "ignored-by-sh".to_string(),
            chat: None,
            out: None,
            depends_on: vec![],
            allow_missing: vec![],
            failover: None,
            spawned_by: None,
            reviews: None,
            continues: None,
            optional: false,
            pos: None,
            workspace: Some(Workspace::Task),
            permission_mode: None,
            check: None,
            condition: None,
            arm: None,
            runs: vec![],
            run_conditions: BTreeMap::new(),
            check_repeats: None,
            cwd: None,
            timeout_secs: None,
            args: vec![],
            env: BTreeMap::new(),
            team_context: None,
        }],
        failover: None,
    }
}

#[tokio::test]
async fn flow_permission_mode_reaches_process_and_explicit_bypass_wins() {
    let root = test_runs_root();
    let mut flow = sh_flow("mode-e2e", "inherit", r#"printf '%s\n' "$@""#);
    // `sh -c` consumes the first appended word as $0; give the script a
    // fixed argv0 so harness flags are visible in "$@".
    flow.harnesses
        .get_mut("shh")
        .unwrap()
        .command
        .as_mut()
        .unwrap()
        .push("sh".into());
    flow.harnesses.get_mut("shh").unwrap().permission_modes = BTreeMap::from([
        (PermissionMode::Bypass, vec!["--test-bypass".to_string()]),
        (PermissionMode::Plan, vec!["--test-plan".to_string()]),
    ]);
    flow.permission_mode = Some(PermissionMode::Plan);
    let mut explicit = flow.tasks[0].clone();
    explicit.id = "explicit-bypass".into();
    explicit.permission_mode = Some(PermissionMode::Bypass);
    flow.tasks.push(explicit);

    let report = run_fixture(&flow, &root).await;
    assert_eq!(report.nodes["inherit"].status, TaskStatus::Done);
    assert_eq!(report.nodes["explicit-bypass"].status, TaskStatus::Done);
    assert!(
        report.nodes["inherit"].output.contains("--test-plan"),
        "inherited argv: {}",
        report.nodes["inherit"].output
    );
    assert!(
        report.nodes["explicit-bypass"]
            .output
            .contains("--test-bypass"),
        "explicit bypass argv: {}",
        report.nodes["explicit-bypass"].output
    );
    assert!(
        !report.nodes["explicit-bypass"]
            .output
            .contains("--test-plan"),
        "explicit bypass must not inherit plan: {}",
        report.nodes["explicit-bypass"].output
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The per-task artifact layout: every attempt lands under
/// `tasks/<id>/<nonce>/` with prompt/out/err/meta, and the manifest
/// indexes it — the substrate fork-resume and the console build on.
#[tokio::test]
async fn artifacts_land_in_per_task_attempt_dirs() {
    let root = test_runs_root();
    let flow = sh_flow("layout-test", "only", "echo hi");
    let report = run_fixture(&flow, &root).await;
    assert_eq!(report.nodes["only"].status, TaskStatus::Done);

    let run_dir = report.out_dir.expect("run dir recorded");
    let attempt = run_dir.join("tasks").join("only").join("r0");
    for f in ["prompt.txt", "out.txt", "err.txt", "meta.json"] {
        assert!(
            attempt.join(f).is_file(),
            "missing {}",
            attempt.join(f).display()
        );
    }
    assert!(
        run_dir.join("tasks").join("only").join("work").is_dir(),
        "work dir created"
    );
    let out = std::fs::read_to_string(attempt.join("out.txt")).unwrap();
    assert!(out.contains("hi"), "captured stdout persisted: {out:?}");
    let prompt = std::fs::read_to_string(attempt.join("prompt.txt")).unwrap();
    assert!(
        prompt.contains("ignored-by-sh"),
        "rendered prompt kept: {prompt:?}"
    );

    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join("manifest.json")).unwrap())
            .unwrap();
    let task = &manifest.tasks["only"];
    assert_eq!(task.harness, "shh");
    assert_eq!(task.attempts["r0"].status, "done");
    let recorded = task.attempts["r0"].out.as_ref().unwrap();
    assert_eq!(recorded.bytes, out.len());
    assert_eq!(
        recorded.sha256,
        artifacts::sha256_hex(out.as_bytes()),
        "manifest checksum matches the file"
    );
}

#[tokio::test]
async fn execution_environment_is_zori_owned_inventoried_and_meta_recorded() {
    let root = test_runs_root();
    let flow = sh_flow(
        "env-layout",
        "only",
        r#"set -eu
test -d "$TMPDIR"
test -d "$CARGO_TARGET_DIR"
case "$TMPDIR" in "$ZORI_OWNED_DIR"/tmp/only/r0) ;; *) echo "bad TMPDIR=$TMPDIR"; exit 9;; esac
case "$ZORI_TMPDIR" in "$ZORI_OWNED_DIR"/tmp/only/r0) ;; *) exit 10;; esac
case "$ZORI_BUILD_DIR" in "$ZORI_OWNED_DIR"/build/only) ;; *) exit 11;; esac
case "$CARGO_TARGET_DIR" in "$ZORI_BUILD_DIR"/cargo-target) ;; *) exit 12;; esac
printf 'tmp=%s
build=%s
' "$TMPDIR" "$ZORI_BUILD_DIR"
"#,
    );
    let report = run_fixture(&flow, &root).await;
    let node = &report.nodes["only"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    let run_dir = report.out_dir.clone().expect("run dir recorded");
    let owned = run_dir.join("zori-owned");
    assert!(owned.join("README.md").is_file());
    assert!(owned.join("tmp/only/r0").is_dir());
    assert!(owned.join("build/only/cargo-target").is_dir());
    let inventory: serde_json::Value = serde_json::from_slice(
        &std::fs::read(owned.join("inventory/only/r0.json")).expect("env inventory"),
    )
    .unwrap();
    assert_eq!(inventory["schema"], 1);
    assert_eq!(inventory["paths"]["tmp"], "zori-owned/tmp/only/r0");
    assert_eq!(
        inventory["paths"]["cargo_target"],
        "zori-owned/build/only/cargo-target"
    );
    assert!(
        inventory["absolute_paths_at_creation"]["tmp"]
            .as_str()
            .unwrap()
            .starts_with('/'),
        "diagnostic absolute tmp path: {inventory}"
    );
    let meta: serde_json::Value =
        serde_json::from_slice(&std::fs::read(run_dir.join("tasks/only/r0/meta.json")).unwrap())
            .unwrap();
    let keys: Vec<&str> = meta["env_keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for key in [
        "ZORI_OWNED_DIR",
        "ZORI_TMPDIR",
        "TMPDIR",
        "ZORI_BUILD_DIR",
        "CARGO_TARGET_DIR",
    ] {
        assert!(keys.contains(&key), "meta env keys miss {key}: {keys:?}");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn task_env_can_deliberately_override_zori_temp_and_cargo_defaults() {
    let root = test_runs_root();
    let custom_tmp = root.join("operator-tmp");
    let custom_target = root.join("operator-cargo");
    std::fs::create_dir_all(&custom_tmp).unwrap();
    std::fs::create_dir_all(&custom_target).unwrap();
    let mut flow = sh_flow(
        "env-override",
        "override",
        r#"set -eu
printf 'tmp=%s
cargo=%s
' "$TMPDIR" "$CARGO_TARGET_DIR"
"#,
    );
    flow.tasks[0]
        .env
        .insert("TMPDIR".into(), custom_tmp.display().to_string());
    flow.tasks[0].env.insert(
        "CARGO_TARGET_DIR".into(),
        custom_target.display().to_string(),
    );
    let report = run_fixture(&flow, &root).await;
    let node = &report.nodes["override"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    assert!(
        node.output
            .contains(&format!("tmp={}", custom_tmp.display())),
        "operator TMPDIR wins after the zori default: {}",
        node.output
    );
    assert!(
        node.output
            .contains(&format!("cargo={}", custom_target.display())),
        "operator CARGO_TARGET_DIR wins after the zori default: {}",
        node.output
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn retry_reuses_task_build_cache_but_not_attempt_tmpdir() {
    let root = test_runs_root();
    let flow = sh_flow(
        "env-retry",
        "retry",
        r#"set -eu
if [ ! -e "$ZORI_TASK_DIR/attempted" ]; then
  echo reused > "$CARGO_TARGET_DIR/incremental-token"
  printf '%s' "$TMPDIR" > "$ZORI_TASK_DIR/tmp-r0"
  printf '%s' "$CARGO_TARGET_DIR" > "$ZORI_TASK_DIR/cargo-r0"
  touch "$ZORI_TASK_DIR/attempted"
  exit 7
fi
test "$(cat "$CARGO_TARGET_DIR/incremental-token")" = reused
printf '%s' "$TMPDIR" > "$ZORI_TASK_DIR/tmp-r1"
printf '%s' "$CARGO_TARGET_DIR" > "$ZORI_TASK_DIR/cargo-r1"
test "$(cat "$ZORI_TASK_DIR/tmp-r0")" != "$TMPDIR"
test "$(cat "$ZORI_TASK_DIR/cargo-r0")" = "$CARGO_TARGET_DIR"
echo retry-ok
"#,
    );
    let report = run_fixture(&flow, &root).await;
    let node = &report.nodes["retry"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    assert!(node.output.contains("retry-ok"));
    let run_dir = report.out_dir.clone().expect("run dir");
    assert!(run_dir.join("zori-owned/inventory/retry/r0.json").is_file());
    assert!(run_dir.join("zori-owned/inventory/retry/r1.json").is_file());
    let _ = std::fs::remove_dir_all(root);
}

/// `workspace: task`: the child actually runs inside its
/// isolated work dir — the fix for agents writing into the repo root.
#[tokio::test]
async fn isolated_workdir_is_the_child_cwd() {
    let root = test_runs_root();
    let flow = sh_flow("workdir-test", "where", "pwd");
    let report = run_fixture(&flow, &root).await;
    let out = &report.nodes["where"].output;
    let expected = report
        .out_dir
        .unwrap()
        .join("tasks/where/work")
        .canonicalize()
        .unwrap();
    assert_eq!(
        std::path::Path::new(out.trim()).canonicalize().unwrap(),
        expected
    );
}

/// The harness cwd flag must be ABSOLUTE: the child already runs inside
/// that directory, and CLIs resolve their cwd flag relative to their own
/// process cwd — a relative `-C`/`--cwd` doubles the path and codex dies
/// instantly with ENOENT (the live zori-review failure of 2026-11-17).
#[test]
fn effective_cwd_is_absolute_so_the_flag_does_not_double() {
    let t = plain_task("t");
    // workspace: task (the default) via a relative work dir, as the
    // tracked driver builds it when the run root is relative.
    let (proc_cwd, flag) =
        effective_cwd(&None, &t, Some(Path::new("zori-runs/r/tasks/t/work"))).expect("cwd");
    assert!(
        proc_cwd.is_absolute(),
        "process cwd must be absolute: {}",
        proc_cwd.display()
    );
    let flag = flag.expect("workspace: task passes the cwd flag");
    assert!(
        flag.is_absolute(),
        "flag cwd must be absolute: {}",
        flag.display()
    );
    // An explicit relative task.cwd gets the same treatment.
    let t2 = Task {
        cwd: Some("rel/dir".into()),
        ..t
    };
    let (proc_cwd, flag) = effective_cwd(&None, &t2, None).expect("cwd");
    assert!(proc_cwd.is_absolute() && flag.expect("flag").is_absolute());
}

/// The postmortem bug: `cwd: ~/x` in the flow, consumed through
/// `workspace: flow`, used to spawn agents in the literal
/// `<zori>/~/x` — the tilde branch never went through `absolute()`.
#[test]
fn flow_cwd_tilde_expands_on_the_workspace_flow_branch() {
    let home = std::env::var("HOME").expect("HOME in the test env");
    let t = Task {
        workspace: Some(Workspace::Flow),
        ..plain_task("t")
    };
    let (proc_cwd, _flag) = effective_cwd(&Some(PathBuf::from("~/repo/x")), &t, None).expect("cwd");
    assert!(proc_cwd.is_absolute(), "absolute: {}", proc_cwd.display());
    assert!(
        !proc_cwd.starts_with("~"),
        "no literal tilde: {}",
        proc_cwd.display()
    );
    assert!(
        proc_cwd.starts_with(&home),
        "anchored at home: {}",
        proc_cwd.display()
    );
    // A bare `~` is the home itself, same value `absolute()` produces.
    let (bare, _) = effective_cwd(&Some(PathBuf::from("~")), &t, None).expect("cwd");
    assert_eq!(bare, artifacts::absolute(Path::new("~")));
}

/// The tracked executor hands `sessions_dir` to the agent CLI (coddy
/// `-sessions-dir`), which resolves it against ITS OWN process cwd — and
/// the runs root is often relative (`zori-runs`). A relative stored path
/// grew a nested sessions tree under a task's work dir, and a
/// `workspace: flow` chat in a project folder would drop the sessions
/// INTO the operator's project. `TrackedRun::new` must store absolute.
#[test]
fn tracked_sessions_dir_is_absolute_even_from_a_relative_root() {
    let root = test_runs_root();
    // A genuinely relative path to the same directory — no chdir (tests
    // run in parallel; the process cwd is global).
    let cwd = std::env::current_dir().unwrap();
    let mut rel = PathBuf::new();
    for _ in cwd.ancestors().skip(1) {
        rel.push("..");
    }
    rel.extend(
        root.strip_prefix(std::path::Path::new("/"))
            .unwrap()
            .components(),
    );
    assert!(
        !rel.is_absolute(),
        "fixture must be relative: {}",
        rel.display()
    );
    let flow = sh_flow("sessions-abs", "only", "echo hi");
    let p = plan(&flow).expect("plan");
    let tr = TrackedRun::new(flow, p, &[], root.join("run"), rel).expect("tracked run");
    assert!(
        tr.sessions_dir.is_absolute(),
        "stored absolute: {}",
        tr.sessions_dir.display()
    );
    assert_eq!(tr.sessions_dir, root.canonicalize().unwrap());
    let _ = std::fs::remove_dir_all(&root);
}

/// Dependency edges carry data: a dep the `in` text does not reference
/// lands in the prompt as a `# <id>` section; a referenced one is not
/// duplicated; an empty `in` becomes just the fed sections.
#[test]
fn dep_edges_feed_outputs_into_the_prompt() {
    let mut outputs = HashMap::new();
    outputs.insert("a".to_string(), "A-OUT".to_string());
    outputs.insert("b".to_string(), "B-OUT".to_string());
    let ctx = PromptCtx::default();

    let t = Task {
        skills: vec![],
        in_field: "Do a review".into(),
        depends_on: vec!["a".into(), "b".into()],
        allow_missing: vec![],
        failover: None,
        ..plain_task("join")
    };
    let p = render_prompt(&t, &HashMap::new(), &outputs, &ctx, None, None).unwrap();
    assert!(
        p.contains("Do a review\n\n# a\nA-OUT\n\n# b\nB-OUT"),
        "sections appended in dep order: {p:?}"
    );

    // Referenced deps keep their hand-placed position, no duplicate.
    let t = Task {
        skills: vec![],
        in_field: "x ${steps.a.output}".into(),
        depends_on: vec!["a".into(), "b".into()],
        allow_missing: vec![],
        failover: None,
        ..plain_task("join")
    };
    let p = render_prompt(&t, &HashMap::new(), &outputs, &ctx, None, None).unwrap();
    assert_eq!(
        p.matches("A-OUT").count(),
        1,
        "referenced dep not re-fed: {p:?}"
    );
    assert!(
        p.contains("# b\nB-OUT"),
        "unreferenced dep still fed: {p:?}"
    );

    // `.dir` and the legacy bare form count as explicit references too:
    // the edge-fed `# a` section must not duplicate the hand-placed ref.
    for template in ["x ${steps.a}", "x ${steps.a.dir}/note.txt"] {
        let t = Task {
            skills: vec![],
            in_field: template.into(),
            depends_on: vec!["a".into()],
            allow_missing: vec![],
            failover: None,
            ..plain_task("join")
        };
        let p = render_prompt(&t, &HashMap::new(), &outputs, &ctx, None, None).unwrap();
        assert!(
            !p.contains("# a\nA-OUT"),
            "{template} suppresses the duplicate edge-fed section: {p:?}"
        );
    }

    // Empty `in`: the fed section IS the prompt (the prompt-block case).
    let t = Task {
        depends_on: vec!["a".into()],
        allow_missing: vec![],
        failover: None,
        ..plain_task("join")
    };
    let p = render_prompt(&t, &HashMap::new(), &outputs, &ctx, None, None).unwrap();
    assert!(p.starts_with("# a\nA-OUT"), "no leading blanks: {p:?}");
}

/// The watchdog's protocol section rides at the very END of the prompt,
/// after `# Output` — the deliverable spec stays the closing instruction
/// for the agent's work, the protocol is meta.
#[test]
fn preamble_section_rides_after_output() {
    let t = Task {
        skills: vec![],
        in_field: "do a review".into(),
        out: Some("a short report".into()),
        ..plain_task("join")
    };
    let pre = "PROTOCOL RULESET";
    let p = render_prompt(
        &t,
        &HashMap::new(),
        &HashMap::new(),
        &PromptCtx::default(),
        Some(pre),
        None,
    )
    .unwrap();
    let out_at = p.find("# Output").expect("output section present");
    let pre_at = p.find(pre).expect("preamble present");
    assert!(pre_at > out_at, "protocol after the output spec: {p:?}");
    assert!(
        p.ends_with("PROTOCOL RULESET\n"),
        "trimmed and terminated: {p:?}"
    );

    // None → no section at all (byte-exact prompts stay byte-exact).
    let bare = render_prompt(
        &t,
        &HashMap::new(),
        &HashMap::new(),
        &PromptCtx::default(),
        None,
        None,
    )
    .unwrap();
    assert!(!bare.contains("PROTOCOL RULESET"));
}

/// A skill block rides AFTER the dependency sections (it is context about
/// the work, as much as a dep's output is) but BEFORE `# Output` and the
/// preamble, so the deliverable spec and the protocol stay the closing
/// instructions the agent reads last.
#[test]
fn skill_section_rides_between_deps_and_output() {
    let mut outputs = HashMap::new();
    outputs.insert("a".to_string(), "A-OUT".to_string());
    let t = Task {
        skills: vec![],
        in_field: "do it".into(),
        depends_on: vec!["a".into()],
        allow_missing: vec![],
        failover: None,
        out: Some("report".into()),
        ..plain_task("join")
    };
    let sk = "# Skill: review\nLook at the boundaries";
    let pre = "PROTOCOL";
    let p = render_prompt(
        &t,
        &HashMap::new(),
        &outputs,
        &PromptCtx::default(),
        Some(pre),
        Some(sk),
    )
    .unwrap();
    let dep_at = p.find("# a\nA-OUT").expect("dep section");
    let skill_at = p.find("# Skill: review").expect("skill section");
    let out_at = p.find("# Output").expect("output section");
    let pre_at = p.find(pre).expect("preamble");
    assert!(dep_at < skill_at, "skills after the dep results: {p:?}");
    assert!(
        skill_at < out_at,
        "skills before the deliverable spec: {p:?}"
    );
    assert!(out_at < pre_at, "spec before the protocol: {p:?}");

    // No skill → the byte-exact prompt is untouched (echo test outputs safe).
    let bare = render_prompt(
        &t,
        &HashMap::new(),
        &outputs,
        &PromptCtx::default(),
        None,
        None,
    )
    .unwrap();
    assert!(
        !bare.contains("# Skill"),
        "no block when none passed: {bare:?}"
    );
}

/// The `prompt` harness runs in-process, and the node's
/// output is its rendered text, and a dependent receives it as a
/// `# prompt` section — the starting-block pattern end to end.
#[tokio::test]
async fn prompt_block_feeds_a_child_process() {
    let root = test_runs_root();
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "catting".to_string(),
        HarnessOverride {
            command: Some(vec!["sh".to_string(), "-c".to_string(), "cat".to_string()]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "prompt-block".into(),
        cwd: None,
        default_timeout_secs: Some(20),
        max_parallel: None,
        permission_mode: None,
        inputs: BTreeMap::new(),
        harnesses,
        tasks: vec![
            Task {
                harness: "prompt".into(),
                in_field: "The project needs a review".into(),
                ..plain_task("prompt")
            },
            Task {
                harness: "catting".into(),
                in_field: "You are a reviewer.".into(),
                depends_on: vec!["prompt".into()],
                allow_missing: vec![],
                failover: None,
                ..plain_task("worker")
            },
        ],
        failover: None,
    };
    let report = run_fixture(&flow, &root).await;
    assert!(
        report.nodes.values().all(|n| n.status == TaskStatus::Done),
        "both nodes done"
    );
    assert_eq!(report.nodes["prompt"].output, "The project needs a review");
    let fed = &report.nodes["worker"].output;
    assert!(
        fed.contains("You are a reviewer.\n\n# prompt\nThe project needs a review"),
        "worker saw the fed section: {fed:?}"
    );
    // The prompt node recorded an attempt like any harness.
    let run_dir = report.out_dir.unwrap();
    let out = std::fs::read_to_string(run_dir.join("tasks/prompt/r0/out.txt")).unwrap();
    assert_eq!(out, "The project needs a review");
    assert_eq!(
        std::fs::read_to_string(run_dir.join("tasks/prompt/r0/err.txt")).unwrap(),
        ""
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// A join can read what its branches wrote on disk via `${steps.<id>.dir}`
/// — the reviewer-writes-a-file, joiner-reads-it pattern from the first
/// real issue-planning run, now without any repo pollution.
#[tokio::test]
async fn join_reads_upstream_work_files_via_steps_dir() {
    let root = test_runs_root();
    let mut harnesses = BTreeMap::new();
    for (id, script) in [
        ("writer", "echo secret-note > note.txt; echo wrote"),
        ("reader", "cat \"$1\""),
    ] {
        harnesses.insert(
            id.to_string(),
            HarnessOverride {
                command: Some(vec!["sh".to_string(), "-c".to_string(), script.to_string()]),
                prompt_via: Some(PromptVia::Arg),
                ..Default::default()
            },
        );
    }
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "steps-dir-test".to_string(),
        cwd: None,
        default_timeout_secs: Some(20),
        max_parallel: None,
        permission_mode: None,
        inputs: BTreeMap::new(),
        harnesses,
        tasks: vec![
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "writer".to_string(),
                harness: "writer".to_string(),
                model: None,
                in_field: "write the note".to_string(),
                chat: None,
                out: None,
                depends_on: vec![],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: false,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "reader".to_string(),
                harness: "reader".to_string(),
                model: None,
                in_field: "${steps.writer.dir}/work/note.txt".to_string(),
                chat: None,
                out: None,
                depends_on: vec!["writer".to_string()],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: false,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
        ],
        failover: None,
    };
    let report = run_fixture(&flow, &root).await;
    assert!(
        report.nodes.values().all(|n| n.status == TaskStatus::Done),
        "both tasks done"
    );
    let out = &report.nodes["reader"].output;
    assert!(
        out.contains("secret-note"),
        "reader got the upstream work file via ${{steps.id.dir}}, got {out:?}"
    );
}

/// `workspace: flow` keeps the pre-isolation behaviour: the child runs in
/// the flow's cwd, for tasks that must operate in the project directly.
#[tokio::test]
async fn workspace_flow_keeps_legacy_cwd() {
    let root = test_runs_root();
    let project = test_runs_root(); // stand-in "project" dir
    let mut flow = sh_flow("legacy-cwd-test", "where", "pwd");
    flow.cwd = Some(project.clone());
    flow.tasks[0].workspace = Some(crate::config::Workspace::Flow);
    let report = run_fixture(&flow, &root).await;
    let out = &report.nodes["where"].output;
    assert!(
        out.contains(&project.file_name().unwrap().to_string_lossy().to_string()),
        "pwd should be the flow cwd {project:?}, got {out:?}"
    );
}

/// Run ids use milliseconds and never collide for back-to-back runs (the
/// whole-second stamp produced duplicate run dirs).
#[tokio::test]
async fn run_ids_do_not_collide_within_a_second() {
    let root = test_runs_root();
    let flow = sh_flow("id-test", "only", "echo x");
    let a = run_fixture(&flow, &root).await;
    let b = run_fixture(&flow, &root).await;
    assert_ne!(
        a.out_dir, b.out_dir,
        "two runs in the same second must get distinct dirs"
    );
}

/// One flow whose single task hangs forever in a custom `bash` harness.
/// The distinctive `exec -a` name is the marker a test greps for to prove
/// the child was actually killed (an exec-replaced `sleep` keeps argv0).
fn hanging_flow(timeout_secs: u64) -> Flow {
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "hanger".to_string(),
        HarnessOverride {
            command: Some(vec![
                "bash".to_string(),
                "-c".to_string(),
                "exec -a zori-probe-hanger sleep 300".to_string(),
            ]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: Some(crate::config::Watchdog {
            retry: Some(0),
            ..Default::default()
        }),
        name: "timeout-test".to_string(),
        cwd: None,
        default_timeout_secs: Some(timeout_secs),
        max_parallel: None,
        permission_mode: None,
        inputs: BTreeMap::new(),
        harnesses,
        tasks: vec![Task {
            role: None,
            read_only: false,
            husky: None,
            view: None,
            skills: vec![],
            watchdog: None,
            id: "slow".to_string(),
            harness: "hanger".to_string(),
            model: None,
            in_field: "prompt that a sleeping process ignores".to_string(),
            chat: None,
            out: None,
            depends_on: vec![],
            allow_missing: vec![],
            failover: None,
            spawned_by: None,
            reviews: None,
            continues: None,
            optional: false,
            pos: None,
            workspace: Some(Workspace::Task),
            permission_mode: None,
            check: None,
            condition: None,
            arm: None,
            runs: vec![],
            run_conditions: BTreeMap::new(),
            check_repeats: None,
            cwd: None,
            timeout_secs: Some(timeout_secs),
            args: vec![],
            env: BTreeMap::new(),
            team_context: None,
        }],
        failover: None,
    }
}

/// Regression for the first real run hanging forever: the timeout branch
/// used to await the stdout/stderr readers *before* killing the child, so
/// on a hung child the readers never returned and the timeout never fired.
/// The whole `run()` is wrapped in an outer timeout: if the bug is back the
/// inner deadline never trips, `run()` blocks, and the outer guard fails
/// the test instead of hanging the suite.
#[tokio::test]
async fn timeout_kills_a_hung_task_instead_of_hanging() {
    let flow = hanging_flow(2);

    let run = tokio::time::timeout(
        Duration::from_secs(20),
        run_fixture(&flow, &test_runs_root()),
    )
    .await;

    let report = run.expect("run must return within its own budget");
    let r = report.nodes.get("slow").expect("slow task result present");
    assert_eq!(r.status, TaskStatus::Failed, "a timed-out task is Failed");
    assert_eq!(r.exit_code, None, "a killed task has no exit code");
    assert!(
        r.stderr.starts_with("TIMED OUT"),
        "stderr should record the timeout, got: {:?}",
        r.stderr
    );

    // The kill must have actually reached the child, not abandoned it.
    // SIGKILL is asynchronous, so poll for the marked process to disappear
    // instead of a single fixed sleep — under a loaded suite (or a box
    // running agents) a fixed 500ms window produced false orphans.
    // `pgrep -f` exit 0 would mean it is still alive.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut gone = false;
    while std::time::Instant::now() < deadline {
        match std::process::Command::new("pgrep")
            .args(["-f", "zori-probe-hanger"])
            .status()
        {
            // pgrep missing (not on this box): the run() returning on time
            // already proves the deadlock fix, so don't fail on the probe.
            Ok(st) => gone = !st.success(),
            Err(_) => {
                gone = true;
                break;
            }
        }
        if gone {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert!(
        gone,
        "timed-out child survived the kill (orphan): pgrep still finds zori-probe-hanger after 5s"
    );
}

/// A descendant can inherit stdin without ever reading it. A blocked write
/// must not hide the harness's own exit or turn it into a watchdog timeout.
#[tokio::test]
async fn failed_leader_with_blocked_stdin_keeps_its_exit_code() {
    let root = test_runs_root();
    let mut flow = sh_flow("input-leak", "worker", "exec 3<&0; sleep 12 <&3 & exit 7");
    flow.tasks[0].in_field = "x".repeat(2 * 1024 * 1024);
    flow.tasks[0].timeout_secs = Some(2);
    flow.tasks[0].watchdog = Some(crate::config::Watchdog {
        retry: Some(0),
        ..Default::default()
    });
    let state = run_fixture(&flow, &root).await;
    let n = &state.nodes["worker"];
    assert_eq!(n.status, TaskStatus::Failed);
    assert_eq!(n.exit_code, Some(7), "{}", n.stderr);
    std::fs::remove_dir_all(root).unwrap();
}

/// A coddy print-mode run writes its session store (session.json,
/// tool_calls/, messages.json) while stdout stays silent until the final
/// answer. The capture loop must surface that store as the node card's
/// live line and growing counters — otherwise a healthy 30-minute coddy
/// task reads as hung ("starting…", 0 bytes, flat spark), which is exactly
/// how the live kimi-k2.6 run looked on 2026-11-28.
#[tokio::test]
async fn coddy_session_store_feeds_the_card_while_stdout_is_silent() {
    let root = test_runs_root();
    let sessions_dir = root.join("sessions");
    let session_dir = sessions_dir.join("sess_live");
    std::fs::create_dir_all(&session_dir).unwrap();

    // A fake coddy: writes its session store at once, then works quietly
    // long enough for the 3 s live tick to poll it.
    let folder = session_dir.display().to_string();
    let script = format!(
        r#"
mkdir -p '{folder}/tool_calls/tc_a'
printf '%s' '{{"messageCount":3,"messagesModTime":2000000000}}' > '{folder}/session.json'
printf 'transcript-bytes' > '{folder}/messages.json'
printf '%s' '{{"version":1,"toolCallId":"functions.edit:1","name":"edit","kind":"edit","status":"completed"}}' > '{folder}/tool_calls/tc_a/meta.json'
printf '%s' '{{"path":"web/panels.js","oldString":"a","newString":"b"}}' > '{folder}/tool_calls/tc_a/args.json'
sleep 5
"#
    );
    let tasks = vec![("live".to_string(), "coddy".to_string(), None, false, vec![])];
    let emitter = Emitter::new(crate::state::RunState::new(
        "run-live".into(),
        "live-flow".into(),
        "test.yml".into(),
        Some(root.join("run")),
        vec![vec!["live".into()]],
        &tasks,
    ));
    let mut rx = emitter.subscribe();

    let session = SessionRef::Coddy {
        sessions_dir: sessions_dir.clone(),
        session_id: "sess_live".into(),
    };
    let argv = vec!["bash".to_string(), "-c".to_string(), script];
    let stop = StopSet {
        node: StopFlag::default(),
        epoch: 0,
        stop_epoch: Arc::new(AtomicU64::new(0)),
        shutdown: StopFlag::default(),
    };
    let saw_line = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_counters = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let monitor = {
        let emitter = emitter.clone();
        let saw_line = saw_line.clone();
        let saw_counters = saw_counters.clone();
        tokio::spawn(async move {
            while let Ok(_notice) = rx.recv().await {
                let snap = emitter.snapshot();
                if let Some(n) = snap.nodes.get("live") {
                    if n.progress.activity == "edit web/panels.js" {
                        saw_line.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    if n.progress.bytes == 16 && n.progress.lines == 3 {
                        saw_counters.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
        })
    };
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        spawn_captured(
            "bash",
            &argv,
            PromptVia::Stdin,
            None,
            None,
            &[],
            Duration::from_secs(25),
            "live",
            &emitter,
            &crate::state::AttemptStart::default(),
            Some(Activity::new(Some(&session))),
            None,
            &stop,
        ),
    )
    .await
    .expect("capture returns within its own budget")
    .expect("spawn ok");
    assert!(
        out.success,
        "fake coddy exits cleanly: exit={:?} timed_out={} stderr={}",
        out.exit_code, out.timed_out, out.stderr
    );

    // The live tick (3 s) ran before the child exited (5 s): one of the
    // revision notices must have observed the session view.
    monitor.abort();
    assert!(
        saw_line.load(std::sync::atomic::Ordering::SeqCst),
        "no snapshot carried the coddy activity line"
    );
    assert!(
        saw_counters.load(std::sync::atomic::Ordering::SeqCst),
        "no snapshot carried the coddy transcript counters (bytes/lines)"
    );
    // The quiet final push must not wipe the line the card already shows.
    let final_view = emitter.snapshot();
    let n = final_view.nodes.get("live").expect("node present");
    assert_eq!(n.progress.activity, "edit web/panels.js");

    let _ = std::fs::remove_dir_all(&root);
}

/// Postmortem bug 1: the live zori-review run showed
/// `failed` nodes with `error: null` in the manifest — nothing recorded
/// WHY an attempt failed. A non-zero exit now records the code, a timeout
/// records the reason, in the manifest and in `err.txt`.
#[tokio::test]
async fn failed_and_timed_out_attempts_record_the_reason_in_the_manifest() {
    // Non-zero exit.
    let flow = sh_flow("manifest-fail", "boom", "echo noisy >&2; exit 3");
    let report = run_fixture(&flow, &test_runs_root()).await;
    let r = &report.nodes["boom"];
    assert_eq!(r.status, TaskStatus::Failed);
    assert_eq!(r.exit_code, Some(3));
    let run_dir = report.out_dir.clone().expect("run has an out dir");
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join("manifest.json")).unwrap())
            .unwrap();
    let att = &manifest.tasks["boom"].attempts["r0"];
    assert_eq!(
        att.error.as_deref(),
        Some("exited with code 3"),
        "manifest names the exit code"
    );
    let err = std::fs::read_to_string(run_dir.join("tasks/boom/r0/err.txt")).unwrap();
    assert!(
        err.contains("noisy"),
        "stderr text still lands in err.txt: {err:?}"
    );
    let _ = std::fs::remove_dir_all(&run_dir);

    // Timeout. A distinct process marker: the suite runs in parallel and
    // the kill-probe test above pgreps for its own marker only.
    let mut flow = hanging_flow(2);
    flow.name = "manifest-timeout".into();
    flow.harnesses.get_mut("hanger").expect("hanger").command = Some(vec![
        "bash".into(),
        "-c".into(),
        "exec -a zori-probe-manifest-hanger sleep 300".into(),
    ]);
    let report = tokio::time::timeout(
        Duration::from_secs(20),
        run_fixture(&flow, &test_runs_root()),
    )
    .await
    .expect("returns within budget");
    assert_eq!(report.nodes["slow"].status, TaskStatus::Failed);
    let run_dir = report.out_dir.clone().expect("out dir");
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join("manifest.json")).unwrap())
            .unwrap();
    let att = &manifest.tasks["slow"].attempts["r0"];
    assert_eq!(
        att.error.as_deref(),
        Some("TIMED OUT after 2s (killed with its process group)"),
        "manifest names the timeout"
    );
    let err = std::fs::read_to_string(run_dir.join("tasks/slow/r0/err.txt")).unwrap();
    assert!(
        err.starts_with("TIMED OUT after 2s"),
        "err.txt carries the timeout prefix: {err:?}"
    );
    let _ = std::fs::remove_dir_all(&run_dir);
}

/// Contract (review minor): a task's own `timeout_secs` must OVERRIDE the
/// flow default, and that must be the value actually enforced. The existing
/// `hanging_flow(n)` sets task == flow == n, so a driver that silently used
/// the flow default and ignored `timeout_secs` would still pass. Here they
/// are DISTINCT: flow default 300s, task 2s. If the task value were
/// ignored, the child (sleep 300) would run to the outer 20s guard and
/// fail this test instead of being killed at ~2s. The manifest reason names
/// "2s", proving the *task* timeout is the one that fired.
#[tokio::test]
async fn task_timeout_overrides_the_flow_default() {
    let mut flow = hanging_flow(300); // flow default 300s
    flow.name = "timeout-precedence".into();
    // A distinct process marker: the suite runs in parallel and the
    // kill-probe test pgreps for `zori-probe-hanger`.
    flow.harnesses.get_mut("hanger").expect("hanger").command = Some(vec![
        "bash".into(),
        "-c".into(),
        "exec -a zori-probe-precedence-hanger sleep 300".into(),
    ]);
    flow.tasks[0].timeout_secs = Some(2); // task wins: 2s, not 300s
    let report = tokio::time::timeout(
        Duration::from_secs(20),
        run_fixture(&flow, &test_runs_root()),
    )
    .await
    .expect("killed near 2s, not held to the 300s flow default");
    assert_eq!(report.nodes["slow"].status, TaskStatus::Failed);
    let run_dir = report.out_dir.clone().expect("out dir");
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(
        manifest.tasks["slow"].attempts["r0"].error.as_deref(),
        Some("TIMED OUT after 2s (killed with its process group)"),
        "the TASK timeout (2s), not the flow default (300s), fired"
    );
    let _ = std::fs::remove_dir_all(&run_dir);
}

/// A completed attempt records ordered wall-clock timestamps.
#[tokio::test]
async fn completed_attempt_records_start_and_end_time() {
    let flow = sh_flow("timing", "tick", "echo hi");
    let report = run_fixture(&flow, &test_runs_root()).await;
    assert_eq!(report.nodes["tick"].status, TaskStatus::Done);
    let run_dir = report.out_dir.clone().expect("run has an out dir");
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join("manifest.json")).unwrap())
            .unwrap();
    let att = &manifest.tasks["tick"].attempts["r0"];
    let started = att
        .started_at
        .expect("a done attempt records when it started");
    let ended = att.ended_at.expect("a done attempt records when it ended");
    assert!(
        started > 0,
        "started_at is a real wall-clock second, not 0/None: {started}"
    );
    assert!(
        ended >= started,
        "ended_at is not before started_at: {started}..{ended}"
    );
    let _ = std::fs::remove_dir_all(&run_dir);
}

/// The pure timeout-resolution helpers, whose precedence the drivers now
/// share. `task_timeout_overrides_the_flow_default` proves the task value
/// is enforced end-to-end; these pin the *fallbacks* that test cannot reach
/// (task None => flow default; flow None => DEFAULT_TIMEOUT_SECS).
#[test]
fn timeout_resolution_precedence_and_fallbacks() {
    let mut t = plain_task("x");
    t.timeout_secs = Some(5);
    assert_eq!(
        timeout_for(&t, 999).as_secs(),
        5,
        "task value wins over flow default"
    );
    t.timeout_secs = None;
    assert_eq!(
        timeout_for(&t, 999).as_secs(),
        999,
        "no task value => flow default"
    );

    let mut flow = sh_flow("to", "t", "echo x");
    flow.default_timeout_secs = Some(42);
    assert_eq!(flow_default_timeout(&flow), 42, "flow value used");
    flow.default_timeout_secs = None;
    assert_eq!(
        flow_default_timeout(&flow),
        DEFAULT_TIMEOUT_SECS,
        "neither set => the crate-wide default"
    );
}

/// The task's captured stdout still reaches a downstream task on the happy
/// path (guards that the SharedBuf reader refactor kept piping output).
#[tokio::test]
async fn happy_path_captures_output_for_downstream() {
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "echoer".to_string(),
        HarnessOverride {
            command: Some(vec!["echo".to_string()]),
            prompt_via: Some(PromptVia::Arg),
            ..Default::default()
        },
    );
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "echo-test".to_string(),
        cwd: None,
        default_timeout_secs: Some(20),
        max_parallel: None,
        permission_mode: None,
        inputs: BTreeMap::new(),
        harnesses,
        tasks: vec![
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "a".to_string(),
                harness: "echoer".to_string(),
                model: None,
                in_field: "hello-from-a".to_string(),
                chat: None,
                out: None,
                depends_on: vec![],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: false,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "b".to_string(),
                harness: "echoer".to_string(),
                model: None,
                in_field: "${steps.a.output}".to_string(),
                chat: None,
                out: None,
                depends_on: vec!["a".to_string()],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: false,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
        ],
        failover: None,
    };
    let report = run_fixture(&flow, &test_runs_root()).await;
    assert!(
        report.nodes.values().all(|n| n.status == TaskStatus::Done),
        "both echo tasks succeed"
    );
    let b = report.nodes.get("b").unwrap();
    assert!(
        b.output.contains("hello-from-a"),
        "b echoes a's captured output, got {:?}",
        b.output
    );
}

/// Regression for the first real `issue-planning` run: a best-effort reviewer
/// branch (an experimental harness that fails in print mode) used to skip the
/// join via strict cascade. With `optional: true` on the branch, the join
/// must still run and see an honest "did not complete" gap instead of its
/// output or a hard `${steps.a.output}` error.
#[tokio::test]
async fn optional_branch_failure_does_not_skip_the_join() {
    let mut harnesses = BTreeMap::new();
    // A harness that always fails (exit 3), ignoring the prompt on stdin.
    harnesses.insert(
        "boom".to_string(),
        HarnessOverride {
            command: Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "exit 3".to_string(),
            ]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    // A harmless echo harness for the join.
    harnesses.insert(
        "echoer".to_string(),
        HarnessOverride {
            command: Some(vec!["echo".to_string()]),
            prompt_via: Some(PromptVia::Arg),
            ..Default::default()
        },
    );
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "optional-test".to_string(),
        cwd: None,
        default_timeout_secs: Some(20),
        max_parallel: None,
        permission_mode: None,
        inputs: BTreeMap::new(),
        harnesses,
        tasks: vec![
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "a".to_string(),
                harness: "boom".to_string(),
                model: None,
                in_field: "ignored".to_string(),
                chat: None,
                out: None,
                depends_on: vec![],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: true,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "join".to_string(),
                harness: "echoer".to_string(),
                model: None,
                in_field: "see ${steps.a.output}".to_string(),
                chat: None,
                out: None,
                depends_on: vec!["a".to_string()],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: false,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
        ],
        failover: None,
    };
    let report = run_fixture(&flow, &test_runs_root()).await;

    let a = report.nodes.get("a").unwrap();
    assert_eq!(a.status, TaskStatus::Failed, "the boom branch fails");
    assert!(a.optional, "the branch is marked optional");

    let join = report.nodes.get("join").expect("join ran");
    assert_eq!(
        join.status,
        TaskStatus::Done,
        "the join must NOT be skipped when only an optional dep failed"
    );
    assert!(
        join.output.contains("did not complete"),
        "the join sees an honest gap for the failed optional branch, got {:?}",
        join.output
    );

    assert_eq!(report.status, crate::state::RunStatus::Completed);
}

#[test]
fn render_argv_never_leaks_live_shell_syntax() {
    // Review (minor): the old renderer left a no-whitespace token like
    // `$(rm -rf)` unquoted and did not escape `$`/backtick inside its
    // double quotes, so the "copy-pasteable" line could run something
    // other than the argv. Safe tokens stay bare; anything else is
    // single-quoted so metacharacters can never look live.
    assert_eq!(render_argv(&[]), "");
    // Bare when wholly shell-safe (incl. `-` and `.`).
    assert_eq!(
        render_argv(&[
            "coddy".into(),
            "--model".into(),
            "gpt-4.1-mini".into(),
            "-C".into()
        ]),
        "coddy --model gpt-4.1-mini -C"
    );
    // Whitespace alone still quotes.
    assert_eq!(render_argv(&["say hi".into()]), "'say hi'");
    // The adversarial cases: none may emerge bare.
    let line = render_argv(&["$(rm -rf)".into()]);
    assert_eq!(line, "'$(rm -rf)'", "command substitution is single-quoted");
    let line = render_argv(&["a`b".into()]);
    assert_eq!(line, "'a`b'", "backtick is quoted so it cannot execute");
    // An embedded single quote uses the POSIX '\'' close/escape idiom.
    assert_eq!(render_argv(&["it's".into()]), r"'it'\''s'");
    // Newlines and tabs become escapes so one token stays one line.
    assert_eq!(render_argv(&["two\nlines".into()]), r"'two\nlines'");
    // Empty token quotes rather than vanishing into a bare nothing.
    assert_eq!(render_argv(&["".into()]), "''");
}

/// A cascaded skip records the required dependency that blocked it.
#[tokio::test]
async fn skipped_dependent_is_recorded_in_the_manifest_with_its_blocker() {
    let mut harnesses = BTreeMap::new();
    // A producer that always fails (exit 3).
    harnesses.insert(
        "boom".to_string(),
        HarnessOverride {
            command: Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "exit 3".to_string(),
            ]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    harnesses.insert(
        "echoer".to_string(),
        HarnessOverride {
            command: Some(vec!["echo".to_string()]),
            prompt_via: Some(PromptVia::Arg),
            ..Default::default()
        },
    );
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "skip-record-test".to_string(),
        cwd: None,
        default_timeout_secs: Some(20),
        max_parallel: None,
        permission_mode: None,
        inputs: BTreeMap::new(),
        harnesses,
        tasks: vec![
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "a".to_string(),
                harness: "boom".to_string(),
                model: None,
                in_field: "ignored".to_string(),
                chat: None,
                out: None,
                depends_on: vec![],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: false,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
            Task {
                role: None,
                read_only: false,
                husky: None,
                view: None,
                skills: vec![],
                watchdog: None,
                id: "b".to_string(),
                harness: "echoer".to_string(),
                model: None,
                in_field: "never runs".to_string(),
                chat: None,
                out: None,
                depends_on: vec!["a".to_string()],
                allow_missing: vec![],
                failover: None,
                spawned_by: None,
                reviews: None,
                continues: None,
                optional: false,
                pos: None,
                workspace: Some(Workspace::Task),
                permission_mode: None,
                check: None,
                condition: None,
                arm: None,
                runs: vec![],
                run_conditions: BTreeMap::new(),
                check_repeats: None,
                cwd: None,
                timeout_secs: None,
                args: vec![],
                env: BTreeMap::new(),
                team_context: None,
            },
        ],
        failover: None,
    };
    let report = run_fixture(&flow, &test_runs_root()).await;
    assert_eq!(report.nodes["a"].status, TaskStatus::Failed);
    assert_eq!(report.nodes["b"].status, TaskStatus::Skipped, "b cascades");

    let run_dir = report.out_dir.clone().expect("run has an out dir");
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join("manifest.json")).unwrap())
            .unwrap();
    let b = manifest
        .tasks
        .get("b")
        .expect("the skipped task is in the index");
    let att = b
        .attempts
        .get("skipped")
        .expect("a skip attempt is recorded");
    assert_eq!(att.status, "skipped");
    let err = att.error.as_deref().unwrap_or_default();
    assert!(
        err.contains("unfinished dependencies") && err.contains("a"),
        "the skip names its blocker 'a', got {err:?}"
    );
    let _ = std::fs::remove_dir_all(&run_dir);
}

/// Use disposable repositories so the default never leaves task branches in
/// the source checkout running these tests.
struct WorktreeFixture {
    root: PathBuf,
    repo: PathBuf,
}

impl WorktreeFixture {
    fn new() -> Self {
        let root = test_runs_root().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        git_test(&repo, &["init", "-q"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        std::fs::write(repo.join("sub/tracked"), "tracked\n").unwrap();
        git_test(&repo, &["add", "."]);
        git_test(&repo, &["commit", "-qm", "base"]);
        Self { root, repo }
    }
}

impl Drop for WorktreeFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn git_test(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn git_flow(repo: &Path, script: &str) -> Flow {
    let mut flow = sh_flow("git-flow", "a.b", script);
    flow.cwd = Some(repo.to_path_buf());
    flow.tasks[0].workspace = None;
    flow
}

#[tokio::test]
async fn worktrees_pin_base_and_isolate_arms_and_keep_their_changes() {
    let test = WorktreeFixture::new();
    let base = git_test(&test.repo, &["rev-parse", "HEAD"]);
    let mut flow = git_flow(
        &test.repo,
        r#"set -eu
git rev-parse HEAD
test ! -e ../../local-only
test "$(pwd)" = "$ZORI_TASK_WORK/sub"
test ! -e result.txt
printf '%s\n' "$ARM" > result.txt
printf '\000\377binary' > binary
"#,
    );
    flow.tasks[0].cwd = Some(test.repo.join("sub"));
    flow.tasks[0].env.insert("ARM".into(), "first".into());
    flow.tasks.push(Task {
        id: "a-b".into(),
        env: BTreeMap::from([("ARM".into(), "second".into())]),
        ..flow.tasks[0].clone()
    });
    let plan = plan(&flow).unwrap();
    let (dir, run_id) = artifacts::reserve_run_dir(&test.root, "pinned").unwrap();
    let tracked = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        dir.clone(),
        dir.join("sessions"),
    )
    .unwrap()
    .with_unattended(true);
    assert_eq!(
        tracked.art.manifest.snapshot().base_commits[&test.repo],
        base
    );
    std::fs::write(test.repo.join("base.txt"), "new base\n").unwrap();
    git_test(&test.repo, &["add", "base.txt"]);
    git_test(&test.repo, &["commit", "-qm", "mid-run commit"]);
    std::fs::write(test.repo.join("local-only"), "uncommitted\n").unwrap();
    // Adoption reloads the old pin even after the source checkout advanced.
    let tracked = TrackedRun::new(flow, plan.clone(), &[], dir.clone(), dir.join("sessions"))
        .unwrap()
        .with_unattended(true);
    let emitter = Emitter::new(crate::state::RunState::new(
        run_id,
        "git-flow".into(),
        "test.yml".into(),
        Some(dir),
        plan.levels,
        &[
            ("a.b".into(), "shh".into(), None, false, vec![]),
            ("a-b".into(), "shh".into(), None, false, vec![]),
        ],
    ));
    tracked.run_all(&emitter).await;
    let state = emitter.snapshot();
    let dirs = &tracked.art.dirs;
    let branches = [("a.b", "first"), ("a-b", "second")].map(|(id, report)| {
        let node = &state.nodes[id];
        assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
        assert_eq!(node.output.trim(), base);
        assert_eq!(
            node.metrics.as_ref().unwrap().verdict.as_deref(),
            Some("accepted")
        );
        assert_eq!(
            std::fs::read_to_string(dirs.worktree_dir(id).join("base.txt")).unwrap(),
            "base\n"
        );
        assert!(!dirs.worktree_dir(id).join("local-only").exists());
        let task_dir = dirs.task_dir(id);
        let stat: serde_json::Value =
            serde_json::from_slice(&std::fs::read(task_dir.join("result.json")).unwrap()).unwrap();
        assert_eq!(stat["files"], 2);
        assert_eq!(
            stat["paths"],
            serde_json::json!(["sub/binary", "sub/result.txt"])
        );
        assert_eq!(stat["additions"], 1);
        assert_eq!(stat["deletions"], 0);
        assert_eq!(
            stat["untracked"],
            serde_json::json!(["sub/binary", "sub/result.txt"])
        );
        assert_eq!(
            stat["hunks"],
            serde_json::json!([{"file":"sub/result.txt","lines":[1,1],"base_lines":[0,0]}])
        );
        let patch = std::fs::read_to_string(task_dir.join("result.patch")).unwrap();
        assert!(patch.contains("GIT binary patch") && patch.contains(&format!("+{report}")));
        assert_eq!(
            patch,
            std::fs::read_to_string(task_dir.join("r0/changes.patch")).unwrap()
        );
        let branch = std::fs::read_to_string(task_dir.join("branch")).unwrap();
        assert_eq!(
            git_test(
                &test.repo,
                &["show", &format!("{}:sub/result.txt", branch.trim())]
            ),
            report
        );
        assert!(git_test(&dirs.worktree_dir(id), &["status", "--porcelain"]).is_empty());
        branch
    });
    assert_ne!(branches[0], branches[1]);
    assert!(!test.repo.join("sub/result.txt").exists());
    assert_eq!(
        git_test(&test.repo, &["status", "--porcelain"]),
        "?? local-only"
    );
}

#[tokio::test]
async fn workspace_modes_keep_in_place_and_scratch_and_report_auto_fallback() {
    let test = WorktreeFixture::new();
    let non_git = test.root.join("non-git");
    std::fs::create_dir_all(&non_git).unwrap();
    let mut flow = git_flow(&non_git, "pwd");
    flow.tasks[0].id = "auto-nongit".into();
    flow.tasks[0].cwd = Some(non_git.clone());
    let auto = flow.tasks[0].clone();
    flow.tasks.extend([
        Task {
            id: "strict-nongit".into(),
            workspace: Some(Workspace::Worktree),
            ..auto.clone()
        },
        Task {
            id: "scratch".into(),
            workspace: Some(Workspace::Task),
            cwd: None,
            ..auto.clone()
        },
        Task {
            id: "explicit-scratch-cwd".into(),
            workspace: Some(Workspace::Task),
            ..auto.clone()
        },
        Task {
            id: "flow".into(),
            workspace: Some(Workspace::Flow),
            cwd: Some(test.repo.join("sub")),
            ..auto.clone()
        },
        Task {
            id: "README".into(),
            workspace: Some(Workspace::Worktree),
            cwd: Some(test.repo.clone()),
            ..auto.clone()
        },
    ]);
    let unborn = test.root.join("unborn");
    std::fs::create_dir_all(&unborn).unwrap();
    git_test(&unborn, &["init", "-q"]);
    flow.tasks.push(Task {
        id: "fallback".into(),
        cwd: Some(unborn),
        ..auto
    });
    let state = run_fixture(&flow, &test.root).await;
    for id in ["auto-nongit", "scratch", "fallback"] {
        let n = &state.nodes[id];
        assert_eq!(n.status, TaskStatus::Done, "{id}: {}", n.stderr);
        assert!(n
            .output
            .trim()
            .ends_with(&format!("tasks/{}/work", artifacts::sanitize_component(id))));
        assert_eq!(
            n.metrics.as_ref().unwrap().workspace_fallback.is_some(),
            id == "fallback"
        );
    }
    assert_eq!(
        state.nodes["flow"].output.trim(),
        test.repo.join("sub").to_str().unwrap()
    );
    assert_eq!(
        state.nodes["explicit-scratch-cwd"].output.trim(),
        non_git.to_str().unwrap()
    );
    assert_eq!(state.nodes["strict-nongit"].status, TaskStatus::Failed);
    assert!(state.nodes["strict-nongit"]
        .stderr
        .contains("not inside a Git repository"));
    assert_eq!(
        state.nodes["README"].status,
        TaskStatus::Done,
        "{}",
        state.nodes["README"].stderr
    );
    assert!(state.nodes["fallback"]
        .stderr
        .contains("Git worktree unavailable, using scratch"));
}

#[tokio::test]
async fn worktree_chains_apply_patches_and_handle_strict_and_optional_conflicts() {
    let test = WorktreeFixture::new();
    let mut flow = git_flow(
        &test.repo,
        r#"set -eu
case "$ARM" in
  a|b) printf '%s\n' "$ARM" > base.txt ;;
  chain) grep -qx a base.txt; printf 'inherited\n' > extra.txt ;;
  join) grep -qx a base.txt; cat ;;
esac
"#,
    );
    let a = Task {
        id: "a".into(),
        env: BTreeMap::from([("ARM".into(), "a".into())]),
        ..flow.tasks[0].clone()
    };
    let worker = |id: &str, arm: &str, deps: &[&str]| Task {
        id: id.into(),
        depends_on: deps.iter().map(|dep| (*dep).into()).collect(),
        allow_missing: vec![],
        failover: None,
        env: BTreeMap::from([("ARM".into(), arm.into())]),
        ..a.clone()
    };
    flow.tasks = vec![
        a.clone(),
        Task {
            spawned_by: None,
            reviews: None,
            continues: None,
            optional: true,
            ..worker("b", "b", &[])
        },
        worker("chain", "chain", &["a"]),
        worker("optional", "join", &["a", "b"]),
        worker("strict", "join", &["b", "a"]),
        Task {
            view: Some("derby".into()),
            ..worker("derby", "noop", &["b", "a"])
        },
    ];
    let state = run_fixture(&flow, &test.root).await;
    for id in ["a", "b", "chain", "optional", "derby"] {
        assert_eq!(
            state.nodes[id].status,
            TaskStatus::Done,
            "{id}: {}",
            state.nodes[id].stderr
        );
    }
    assert!(state.nodes["optional"]
        .output
        .contains("patch did not apply"));
    assert_eq!(state.nodes["strict"].status, TaskStatus::Failed);
    assert_eq!(
        state.nodes["strict"]
            .metrics
            .as_ref()
            .unwrap()
            .verdict
            .as_deref(),
        Some("patch-conflict")
    );
    let dir = RunDirs::open(state.out_dir.unwrap());
    assert!(
        std::fs::read_to_string(dir.attempt_dir("strict", "r0").join("err.txt"))
            .unwrap()
            .contains("patch-conflict")
    );
    let chain = std::fs::read_to_string(dir.task_dir("chain").join("result.patch")).unwrap();
    assert!(chain.contains("+a") && chain.contains("+inherited"));
    assert_eq!(
        std::fs::read_to_string(dir.worktree_dir("derby").join("base.txt")).unwrap(),
        "base\n"
    );
}

#[tokio::test]
async fn worktree_capture_excludes_generated_dirs_but_keeps_source_and_binary_files() {
    let test = WorktreeFixture::new();
    std::fs::create_dir_all(test.repo.join("target")).unwrap();
    std::fs::write(
        test.repo.join("target/tracked.txt"),
        "tracked-before
",
    )
    .unwrap();
    git_test(&test.repo, &["add", "target/tracked.txt"]);
    git_test(
        &test.repo,
        &["commit", "-qm", "track intentional target file"],
    );
    let flow = git_flow(
        &test.repo,
        r#"set -eu
mkdir -p target/debug node_modules/pkg .venv/lib src crates/api/target/debug src/targets
echo rust-build > target/debug/build-output
echo tracked-after >> target/tracked.txt
echo nested-rust-build > crates/api/target/debug/output
echo dependency > node_modules/pkg/index.js
echo second-dependency > node_modules/pkg/second.js
echo virtualenv > .venv/lib/python.o
echo meaningful > src/meaningful.txt
echo plural-not-excluded > src/targets/meaningful.txt
printf '\000\377binary' > src/blob.bin
echo deliberate > target/deliberately-staged.txt
git add target/deliberately-staged.txt
"#,
    );
    let state = run_fixture(&flow, &test.root).await;
    let node = &state.nodes["a.b"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    let dirs = RunDirs::open(state.out_dir.clone().unwrap());
    let task_dir = dirs.task_dir("a.b");
    for name in [
        "r0/changes.patch",
        "r0/delta.patch",
        "result.patch",
        "delta.patch",
    ] {
        let patch = std::fs::read(task_dir.join(name)).unwrap();
        let text = String::from_utf8_lossy(&patch);
        for generated in [
            "target/debug/build-output",
            "crates/api/target/debug/output",
            "node_modules/pkg/index.js",
            "node_modules/pkg/second.js",
            ".venv/lib/python.o",
        ] {
            assert!(
                !text.contains(generated),
                "{name} must not contain generated path {generated}"
            );
        }
        assert!(
            text.contains("src/meaningful.txt"),
            "{name} keeps meaningful untracked source"
        );
        assert!(
            text.contains("target/tracked.txt"),
            "{name} keeps tracked content even below a generated directory"
        );
        assert!(
            text.contains("target/deliberately-staged.txt"),
            "{name} keeps explicit index intent as the documented escape hatch"
        );
    }
    let patch = std::fs::read(task_dir.join("r0/changes.patch")).unwrap();
    assert!(
        patch
            .windows(b"GIT binary patch".len())
            .any(|w| w == b"GIT binary patch"),
        "binary-capable capture is preserved"
    );
    let stat: serde_json::Value =
        serde_json::from_slice(&std::fs::read(task_dir.join("r0/diffstat.json")).unwrap()).unwrap();
    assert_eq!(
        stat["untracked"],
        serde_json::json!([
            "src/blob.bin",
            "src/meaningful.txt",
            "src/targets/meaningful.txt"
        ])
    );
    assert_eq!(stat["capture_exclusions"]["count"], 4);
    assert_eq!(stat["capture_exclusions"]["truncated"], false);
    let examples = stat["capture_exclusions"]["examples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect::<Vec<_>>();
    for collapsed in [
        ".venv/",
        "crates/api/target/",
        "node_modules/",
        "target/debug/",
    ] {
        assert!(
            examples.contains(&collapsed),
            "collapsed generated audit misses {collapsed}: {examples:?}"
        );
    }
    let rules = stat["capture_exclusions"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(rules.iter().any(|r| r.starts_with("target:")), "{rules:?}");
    assert!(
        rules.iter().any(|r| r.starts_with("node_modules:")),
        "{rules:?}"
    );
    assert!(rules.iter().any(|r| r.starts_with(".venv:")), "{rules:?}");
    let worktree = dirs.worktree_dir("a.b");
    assert!(worktree.join("target/debug/build-output").is_file());
    assert!(worktree.join("crates/api/target/debug/output").is_file());
    assert!(worktree.join("node_modules/pkg/index.js").is_file());
    assert!(worktree.join("node_modules/pkg/second.js").is_file());
    assert!(worktree.join(".venv/lib/python.o").is_file());
}

#[tokio::test]
async fn retried_worktree_captures_failure_before_reset_and_accepts_fresh_result() {
    let test = WorktreeFixture::new();
    let mut flow = git_flow(
        &test.repo,
        r#"set -eu
test "$(cat base.txt)" = base
test ! -e failed-attempt
if [ ! -e "$ZORI_TASK_DIR/attempted" ]; then
  echo failed > base.txt
  echo leftover > failed-attempt
  touch "$ZORI_TASK_DIR/attempted"
  exit 7
fi
echo accepted > base.txt
"#,
    );
    flow.tasks[0].id = "retry".into();
    let state = run_fixture(&flow, &test.root).await;
    let n = &state.nodes["retry"];
    assert_eq!(n.status, TaskStatus::Done, "{}", n.stderr);
    let m = n.metrics.as_ref().unwrap();
    assert_eq!(
        (m.attempts, m.retries, m.nudges, m.asks, m.timeouts),
        (2, 1, 0, 0, 0)
    );
    assert!(m.tokens.is_none() && m.cost_usd.is_none());
    assert_eq!(m.usage_source, "none");
    let dir = RunDirs::open(state.out_dir.unwrap());
    let task = dir.task_dir("retry");
    let failed = std::fs::read_to_string(task.join("r0/changes.patch")).unwrap();
    let accepted = std::fs::read_to_string(task.join("result.patch")).unwrap();
    assert!(failed.contains("+failed") && failed.contains("failed-attempt"));
    assert!(accepted.contains("+accepted") && !accepted.contains("failed-attempt"));
    assert!(!dir.worktree_dir("retry").join("failed-attempt").exists());
}

#[test]
fn worktree_dry_preview_maps_the_git_subdirectory_and_keeps_work_root() {
    let test = WorktreeFixture::new();
    let mut flow = git_flow(&test.repo, ":");
    flow.tasks[0].cwd = Some(test.repo.join("sub"));
    let (ctx, flag) = preview_paths(&flow, &flow.tasks[0]).unwrap();
    let work = ctx.work_dir.unwrap();
    assert!(work.ends_with("<run-id>/worktrees/a-2eb"));
    assert_eq!(flag.unwrap(), work.join("sub"));
    assert!(!work.exists());
}

#[tokio::test]
async fn worktree_steer_keeps_files_and_a_rerun_archives_uncaptured_edits() {
    let test = WorktreeFixture::new();
    let mut flow: Flow = serde_yaml::from_str(
        r#"
name: steer-worktree
watchdog: {retry: 0, nudges: 0, ask: false}
harnesses:
  codex:
    command:
      - sh
      - -c
      - |
        if test -f marker; then
          test -f "$CARGO_TARGET_DIR/steer-cache"
          printf 'second\n' >> marker
          printf '%s' "$TMPDIR" > "$ZORI_TASK_DIR/tmp-steer"
          printf '%s' "$CARGO_TARGET_DIR" > "$ZORI_TASK_DIR/cargo-steer"
          echo '{"type":"turn.completed","usage":{"input_tokens":5,"output_tokens":2}}'
        else
          mkdir -p "$CARGO_TARGET_DIR"
          echo cache > "$CARGO_TARGET_DIR/steer-cache"
          printf '%s' "$TMPDIR" > "$ZORI_TASK_DIR/tmp-first"
          printf '%s' "$CARGO_TARGET_DIR" > "$ZORI_TASK_DIR/cargo-first"
          printf 'first\n' > marker
          echo '{"type":"thread.started","thread_id":"mock-thread"}'
          echo '{"type":"turn.completed","usage":{"input_tokens":4,"output_tokens":1,"cached_input_tokens":0}}'
        fi
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"Complete."}}'
tasks:
  - {id: agent, harness: codex, in: go}
"#,
    )
    .unwrap();
    flow.cwd = Some(test.repo.clone());
    let plan = plan(&flow).unwrap();
    let (dir, run_id) = artifacts::reserve_run_dir(&test.root, "steer").unwrap();
    let tracked =
        TrackedRun::new(flow, plan.clone(), &[], dir.clone(), dir.join("sessions")).unwrap();
    let emitter = Emitter::new(crate::state::RunState::new(
        run_id,
        "steer-worktree".into(),
        "test.yml".into(),
        Some(dir),
        plan.levels,
        &[("agent".into(), "codex".into(), None, false, vec![])],
    ));
    tracked.run_all(&emitter).await;
    tracked
        .steer(&emitter, "agent", "continue", None)
        .await
        .unwrap();
    let state = emitter.snapshot();
    let node = &state.nodes["agent"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    let metrics = node.metrics.as_ref().unwrap();
    assert_eq!(metrics.attempts, 2);
    assert_eq!(metrics.usage_source, "codex");
    let tokens = metrics.tokens.as_ref().unwrap();
    assert_eq!(
        (tokens.input, tokens.output, tokens.cached),
        (9, 3, Some(0))
    );
    let dirs = &tracked.art.dirs;
    let checkout = dirs.worktree_dir("agent");
    assert_eq!(
        std::fs::read_to_string(checkout.join("marker")).unwrap(),
        "first\nsecond\n"
    );
    let task_dir = dirs.task_dir("agent");
    assert_ne!(
        std::fs::read_to_string(task_dir.join("tmp-first")).unwrap(),
        std::fs::read_to_string(task_dir.join("tmp-steer")).unwrap(),
        "a steer gets fresh attempt-local temp state"
    );
    assert_eq!(
        std::fs::read_to_string(task_dir.join("cargo-first")).unwrap(),
        std::fs::read_to_string(task_dir.join("cargo-steer")).unwrap(),
        "a steer keeps the task-shared incremental build cache"
    );
    let inventory_dir = dirs.zori_owned_dir().join("inventory/agent");
    assert!(inventory_dir.join("r0.json").is_file());
    assert!(
        std::fs::read_dir(&inventory_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.file_name().to_string_lossy().starts_with('t')),
        "the steer execution has its own env inventory"
    );

    std::fs::write(checkout.join("unsaved.txt"), "after last capture\n").unwrap();
    tracked.rerun(&emitter, "agent").await.unwrap();
    assert_eq!(emitter.snapshot().nodes["agent"].status, TaskStatus::Done);
    assert_eq!(
        std::fs::read_to_string(checkout.join("marker")).unwrap(),
        "first\n"
    );
    assert!(!checkout.join("unsaved.txt").exists());
    let backup = dirs
        .attempt_dir("agent", "r0-2")
        .join("before-reset/changes.patch");
    assert!(std::fs::read_to_string(backup)
        .unwrap()
        .contains("+after last capture"));
}

#[tokio::test]
async fn diamond_dag_read_only_reviewers_and_branch_edits_join_without_conflict() {
    let test = WorktreeFixture::new();
    let mut flow = git_flow(
        &test.repo,
        r#"set -eu
case "$ARM" in
  impl) printf 'impl-v1\n' > base.txt ;;
  review) grep -qx 'impl-v1' base.txt ;;
  fix) grep -qx 'impl-v1' base.txt; printf 'impl-v2\n' >> base.txt ;;
  branch_a) grep -qx 'impl-v1' base.txt; printf 'from-a\n' > a.txt ;;
  branch_b) grep -qx 'impl-v1' base.txt; printf 'from-b\n' > b.txt ;;
  join)
    grep -qx 'impl-v1' base.txt
    grep -qx 'from-a' a.txt
    grep -qx 'from-b' b.txt
    printf 'joined\n' > joined.txt
    ;;
esac
"#,
    );
    let base_task = flow.tasks[0].clone();
    let worker = |id: &str, arm: &str, deps: &[&str]| Task {
        id: id.into(),
        depends_on: deps.iter().map(|dep| (*dep).into()).collect(),
        allow_missing: vec![],
        failover: None,
        env: BTreeMap::from([("ARM".into(), arm.into())]),
        ..base_task.clone()
    };
    flow.tasks = vec![
        worker("impl", "impl", &[]),
        worker("review-a", "review", &["impl"]),
        worker("review-b", "review", &["impl"]),
        worker("fix", "fix", &["impl", "review-a", "review-b"]),
        worker("branch-a", "branch_a", &["impl"]),
        worker("branch-b", "branch_b", &["impl"]),
        // Depends only on the two parallel branches (not directly on `impl`).
        worker("join", "join", &["branch-a", "branch-b"]),
    ];
    let state = run_fixture(&flow, &test.root).await;
    for id in [
        "impl", "review-a", "review-b", "fix", "branch-a", "branch-b", "join",
    ] {
        assert_eq!(
            state.nodes[id].status,
            TaskStatus::Done,
            "{id}: {}",
            state.nodes[id].stderr
        );
    }
    let dirs = RunDirs::open(state.out_dir.unwrap());
    // Read-only reviewers emit empty delta.patch while preserving cumulative result.patch.
    assert!(std::fs::read(dirs.task_dir("review-a").join("delta.patch"))
        .unwrap()
        .is_empty());
    assert!(std::fs::read(dirs.task_dir("review-b").join("delta.patch"))
        .unwrap()
        .is_empty());
    assert_eq!(
        std::fs::read_to_string(dirs.worktree_dir("fix").join("base.txt")).unwrap(),
        "impl-v1\nimpl-v2\n"
    );
    assert_eq!(
        std::fs::read_to_string(dirs.worktree_dir("join").join("joined.txt")).unwrap(),
        "joined\n"
    );
}

#[tokio::test]
async fn team_context_and_zori_team_skill_inject_live_colleagues() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-team-ctx-test"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow: Flow = serde_yaml::from_str(
        r#"
name: team-demo
team_context: true
inputs:
  goal: Ship runtime CLI and team context
tasks:
  - id: architect
    harness: echo
    workspace: task
    in: Decide architecture
    out: Architecture notes
  - id: backend
    harness: echo
    workspace: task
    depends_on: [architect]
    skills: [zori-team]
    in: Build the runtime client
    out: Working client
  - id: reviewer
    harness: echo
    workspace: task
    depends_on: [backend]
    in: Review implementation
"#,
    )
    .unwrap();
    let state = run_fixture_with_inputs(
        &flow,
        &dir,
        &[("goal".into(), "Runtime override goal".into())],
    )
    .await;
    assert_eq!(state.nodes["backend"].status, TaskStatus::Done);
    let out = &state.nodes["backend"].output;
    assert!(out.contains("# Zori team context"), "{out}");
    assert!(out.contains("Goal: Runtime override goal"), "{out}");
    assert!(
        !out.contains("Goal: Ship runtime CLI and team context"),
        "{out}"
    );
    assert!(out.contains("- architect: done, upstream"), "{out}");
    assert!(out.contains("- reviewer: pending, downstream"), "{out}");
    assert!(out.contains("# Skill: zori-team"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn plan_rejects_pipeline_task_without_prompt() {
    let root: Flow = serde_yaml::from_str(
        r#"
name: prompt-gate
tasks:
  - id: root
    harness: echo
    workspace: task
"#,
    )
    .unwrap();
    let err = plan(&root).unwrap_err().to_string();
    assert!(
        err.contains("task 'root': prompt (in) is empty"),
        "a missing `in` must fail like it did before `in` gained a serde default: {err}"
    );

    let fed: Flow = serde_yaml::from_str(
        r#"
name: prompt-gate
tasks:
  - id: root
    harness: echo
    workspace: task
    in: Decide
  - id: child
    harness: echo
    workspace: task
    depends_on: [root]
"#,
    )
    .unwrap();
    assert!(
        plan(&fed).is_ok(),
        "a task fed by dependencies needs no `in`"
    );
}

#[test]
fn failover_targets_are_validated_at_plan_time() {
    let base = |target: &str| {
        serde_yaml::from_str::<crate::config::Flow>(&format!(
            "name: f\nfailover:\n  mode: ask\n  to: [{target}]\ntasks:\n  - {{id: a, harness: codex, model: gpt, in: hi}}\n"
        ))
        .unwrap()
    };
    let err = plan(&base("echo")).unwrap_err().to_string();
    assert!(err.contains("not an agent harness"), "{err}");
    let err = plan(&base("echo/model")).unwrap_err().to_string();
    assert!(
        err.contains("not an agent harness") || err.contains("cannot set a model"),
        "{err}"
    );
    let err = plan(&base("nosuch/model")).unwrap_err().to_string();
    assert!(err.contains("unknown harness"), "{err}");
}
