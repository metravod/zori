//! Unit and integration tests for Zori Crew (ADR §10.3(A)).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::config::{
    CrewConfig, Flow, FlowMode, HarnessOverride, Orchestration, OrchestrationMode, PermissionMode,
    PromptVia, ResolvedCrewConfig, Task,
};
use crate::control::{AgentClaims, AgentScope};
use crate::crew::context::{
    attach_crew_skill, is_connector_resumable, is_member_read_only, render_fresh_prompt,
    render_resume_prompt, truncate_chat_summary, CHAT_SUMMARY_MAX_CHARS,
};
use crate::crew::diff::{
    capped_changes_diff, capture_post_diff, capture_pre_snapshot, MAX_CHANGES_DIFF_BYTES,
};
use crate::crew::model::{
    AskWaitStatus, ChainStatus, CrewMessage, CrewMessageKind, CrewState, InvocationStatus,
    InvocationTrigger,
};
use crate::crew::scheduler::{
    handle_members_removed, recover_crew_on_load, settle_crew_shutdown, CrewCoordinator,
};
use crate::gc::{self, GcKind, GcOptions};
use crate::runner::{plan, TrackedRun};
use crate::state::{
    AttemptSpan, Emitter, RunKind, RunState, RunStatus, SessionRef, TaskMeta, TaskStatus,
};

fn temp_dir(tag: &str) -> PathBuf {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "zori-crew-test-{}-{}-{}",
        std::process::id(),
        tag,
        uniq
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn crew_task(id: &str, harness: &str, role: Option<&str>, read_only: bool) -> Task {
    Task {
        id: id.to_string(),
        role: role.map(str::to_string),
        read_only,
        harness: harness.to_string(),
        husky: None,
        view: None,
        model: None,
        in_field: String::new(),
        out: None,
        depends_on: Vec::new(),
        spawned_by: None,
        reviews: None,
        continues: None,
        optional: false,
        cwd: None,
        workspace: None,
        permission_mode: None,
        check: None,
        timeout_secs: Some(30),
        args: Vec::new(),
        env: BTreeMap::new(),
        pos: None,
        chat: None,
        watchdog: None,
        skills: Vec::new(),
        team_context: None,
    }
}

fn crew_flow(name: &str, cwd: Option<PathBuf>, tasks: Vec<Task>) -> Flow {
    Flow {
        name: name.to_string(),
        mode: FlowMode::Crew,
        crew: None,
        cwd,
        permission_mode: None,
        default_timeout_secs: Some(30),
        max_parallel: None,
        inputs: BTreeMap::new(),
        harnesses: BTreeMap::new(),
        watchdog: None,
        skills: Vec::new(),
        skills_dirs: Vec::new(),
        team_context: None,
        orchestration: None,
        tasks,
    }
}

fn sh_override(script: &str) -> HarnessOverride {
    HarnessOverride {
        command: Some(vec!["sh".into(), "-c".into(), script.into()]),
        prompt_via: Some(PromptVia::Stdin),
        ..Default::default()
    }
}

pub(super) fn build_crew_runtime(
    flow: Flow,
    run_dir: &Path,
) -> (Emitter, TrackedRun, Arc<CrewCoordinator>) {
    std::fs::create_dir_all(run_dir).unwrap();
    let p = plan(&flow).unwrap();
    let flow_path = run_dir.join("flow.yml");
    std::fs::write(&flow_path, serde_yaml::to_string(&flow).unwrap()).unwrap();
    let tracked = TrackedRun::new(
        flow.clone(),
        p.clone(),
        &[],
        run_dir.to_path_buf(),
        run_dir.join("sessions"),
    )
    .unwrap()
    .with_external_shutdown();
    let tasks_meta: Vec<TaskMeta> = flow
        .tasks
        .iter()
        .map(|t| {
            (
                t.id.clone(),
                t.harness.clone(),
                t.model.clone(),
                false,
                vec![],
            )
        })
        .collect();
    let mut state = RunState::new(
        run_dir.file_name().unwrap().to_string_lossy().into_owned(),
        flow.name.clone(),
        flow_path,
        Some(run_dir.to_path_buf()),
        p.levels.clone(),
        &tasks_meta,
    );
    state.kind = RunKind::Crew;
    state.crew = Some(CrewState::from_config(
        ResolvedCrewConfig::from_flow(&flow),
        flow.crew.as_ref().is_some_and(|c| c.auto_paused),
    ));
    for t in &flow.tasks {
        if let Some(n) = state.nodes.get_mut(&t.id) {
            n.role = t.role.clone();
            n.resumable = Some(
                crate::runner::connector_for(&flow, t)
                    .map(|c| is_connector_resumable(&c))
                    .unwrap_or(true),
            );
        }
    }
    let emitter = Emitter::new(state);
    let coord = CrewCoordinator::new(emitter.clone(), tracked.clone());
    (emitter, tracked, coord)
}

async fn wait_until<F: Fn() -> bool>(timeout: Duration, cond: F) {
    let start = tokio::time::Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < timeout,
            "timed out after {:?} waiting for condition",
            timeout
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// --------------------------------------------------------------------------
// 1. Backward compatibility & GC protection
// --------------------------------------------------------------------------

#[test]
fn legacy_state_json_and_flow_yaml_deserialize_compatibly() {
    // Legacy Pipeline flow YAML (no mode/crew/role/read_only).
    let legacy_yaml = "name: old-pipe\ntasks:\n  - id: build\n    harness: echo\n    in: hello\n";
    let flow: Flow = serde_yaml::from_str(legacy_yaml).unwrap();
    assert_eq!(flow.mode, FlowMode::Pipeline);
    assert!(flow.crew.is_none());
    assert!(!flow.tasks[0].read_only);
    assert!(flow.tasks[0].role.is_none());
    // Pipeline mode is omitted when re-serialized.
    let dumped = serde_yaml::to_string(&flow).unwrap();
    assert!(!dumped.contains("mode:"));

    // Legacy chat state.json (`is_chat: true`, no `kind` field) normalizes to RunKind::Chat.
    let legacy_chat_json = serde_json::json!({
        "run_id": "chat-1",
        "flow_name": "Planner",
        "is_chat": true,
        "flow_path": "chat.yml",
        "out_dir": null,
        "status": "completed",
        "levels": [["chat"]],
        "nodes": {},
        "created_at": 100,
        "updated_at": 101
    });
    let st: RunState = serde_json::from_value(legacy_chat_json).unwrap();
    assert_eq!(st.kind, RunKind::Chat);
    assert!(st.is_chat);
    assert!(st.crew.is_none());

    // Legacy pipeline state.json (`is_chat: false`, no `kind`) normalizes to RunKind::Pipeline.
    let legacy_pipe_json = serde_json::json!({
        "run_id": "pipe-1",
        "flow_name": "Build",
        "is_chat": false,
        "flow_path": "flow.yml",
        "out_dir": null,
        "status": "completed",
        "levels": [],
        "nodes": {},
        "created_at": 100,
        "updated_at": 101
    });
    let st: RunState = serde_json::from_value(legacy_pipe_json).unwrap();
    assert_eq!(st.kind, RunKind::Pipeline);
    assert!(!st.is_chat);
}

/// A pre-Crew `state.json` of a Pipeline run that already carries attempt
/// slices must load as a plain Pipeline run with the slices intact.
#[test]
fn legacy_pipeline_state_with_attempt_slices_loads_as_pipeline() {
    let mut current = RunState::new(
        "pipe-slices".into(),
        "Build".into(),
        "flow.yml".into(),
        None,
        vec![vec!["build".to_string()]],
        &[("build".into(), "echo".into(), None, false, vec![])],
    );
    current.kind = RunKind::Pipeline;
    let node = current.nodes.get_mut("build").unwrap();
    let span = AttemptSpan {
        started_at: 5,
        turn_start: Some(0),
        turn_end: Some(4),
        ..AttemptSpan::default()
    };
    node.attempts.push(span);
    let mut legacy = serde_json::to_value(&current).unwrap();
    legacy.as_object_mut().unwrap().remove("kind");
    assert!(legacy.to_string().contains("\"turn_start\":0"));

    let loaded: RunState = serde_json::from_value(legacy).unwrap();
    assert_eq!(loaded.kind, RunKind::Pipeline);
    assert!(loaded.crew.is_none());
    let span = &loaded.nodes["build"].attempts[0];
    assert_eq!((span.turn_start, span.turn_end), (Some(0), Some(4)));
}

#[test]
fn gc_protects_crew_runs_in_dry_run_and_apply() {
    let root = temp_dir("gc-protect");
    let run_dir = root.join("alpha-crew-100");
    let flow = crew_flow(
        "alpha-crew",
        None,
        vec![crew_task("dev", "echo", Some("Dev"), false)],
    );
    let (emitter, _tracked, _coord) = build_crew_runtime(flow, &run_dir);
    // Mark everything old and completed so a pipeline run would be eligible for deletion.
    emitter.mutate_control(|st| {
        st.created_at = 100;
        st.updated_at = 100;
        st.activity_at = Some(100);
        st.status = RunStatus::Completed;
        if let Some(n) = st.nodes.get_mut("dev") {
            n.status = TaskStatus::Done;
            n.finished_at = Some(100);
        }
    });
    let snap = emitter.persistence_snapshot();
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec_pretty(&snap).unwrap(),
    )
    .unwrap();

    let opts = GcOptions {
        runs_root: root.clone(),
        min_age_secs: 0,
        kinds: GcKind::all(),
        run_ids: Vec::new(),
        now: Some(1_000_000),
    };
    let mut report = gc::collect(&opts).unwrap();
    let run_entry = report
        .runs
        .iter()
        .find(|r| r.run_id == "alpha-crew-100")
        .expect("crew run in gc report");
    assert!(!run_entry.terminal, "crew run must never be terminal to GC");
    assert!(
        run_entry
            .protections
            .iter()
            .any(|p| p == "crew-run-protected"),
        "expected crew-run-protected, got {:?}",
        run_entry.protections
    );
    assert_eq!(report.totals.candidates, 0);

    gc::apply(&mut report);
    assert!(
        run_dir.join("state.json").is_file(),
        "crew run must survive gc::apply"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// --------------------------------------------------------------------------
// 2. Crew validation & zori-crew skill auto-attachment + override
// --------------------------------------------------------------------------

#[test]
fn crew_validation_rules_and_skill_override() {
    let mut bad_flow = crew_flow(
        "bad-crew",
        None,
        vec![
            {
                let mut t = crew_task("user", "echo", None, false);
                t.depends_on = vec!["other".into()];
                t.in_field = "use ${steps.other.output}".into();
                t.reviews = Some("other".into());
                t.view = Some("derby".into());
                t
            },
            crew_task("bad.name", "echo", Some(&"x".repeat(501)), false),
        ],
    );
    bad_flow.orchestration = Some(Orchestration {
        mode: OrchestrationMode::Autonomous,
        ..Default::default()
    });
    let errs = crate::ui::validate_flow_spec(&bad_flow).unwrap_err();
    let joined = errs.join("\n");
    assert!(joined.contains("reserved"), "{joined}");
    assert!(joined.contains("depends_on"), "{joined}");
    assert!(joined.contains("${steps.*}"), "{joined}");
    assert!(joined.contains("reviews"), "{joined}");
    assert!(joined.contains("view"), "{joined}");
    assert!(joined.contains("bad.name"), "{joined}");
    assert!(joined.contains("500 characters"), "{joined}");
    assert!(joined.contains("orchestration"), "{joined}");

    // Empty `in` and empty `tasks` are valid for Crew.
    let empty_crew = crew_flow("fresh-crew", None, vec![]);
    assert!(crate::ui::validate_flow_spec(&empty_crew).is_ok());

    // Auto-attach `zori-crew` skill + disable via `crew.skill: false` + override via skills_dirs.
    let mut flow = crew_flow(
        "skill-crew",
        None,
        vec![crew_task("arch", "echo", Some("Architect"), true)],
    );
    let mut t = flow.tasks[0].clone();
    attach_crew_skill(&flow, &mut t);
    assert!(t.skills.contains(&"zori-crew".to_string()));

    flow.crew = Some(CrewConfig {
        skill: Some(false),
        ..Default::default()
    });
    let mut t_disabled = flow.tasks[0].clone();
    attach_crew_skill(&flow, &mut t_disabled);
    assert!(!t_disabled.skills.contains(&"zori-crew".to_string()));

    // Override built-in zori-crew via flow.skills_dirs.
    let skills_root = temp_dir("skill-override");
    std::fs::write(
        skills_root.join("zori-crew.md"),
        "---\ndescription: custom override\n---\nCUSTOM_CREW_SKILL_MARKER\n",
    )
    .unwrap();
    flow.crew = None;
    flow.skills_dirs = vec![skills_root.clone()];
    let run_dir = temp_dir("skill-run");
    let (emitter, _tracked, coord) = build_crew_runtime(flow.clone(), &run_dir);
    let (_msg, _chain, invs) = coord
        .send_user_message(vec!["arch".into()], "hi".into(), None, false)
        .unwrap();
    let snap = emitter.persistence_snapshot();
    let conn = crate::connectors::resolve("echo", None).unwrap();
    let rendered = render_fresh_prompt(
        &snap,
        &flow,
        &flow.tasks[0],
        &conn,
        &invs[0],
        "/tmp",
        None,
        "fresh",
    )
    .unwrap();
    assert!(rendered.contains("# Zori crew context"), "{rendered}");
    assert!(rendered.contains("# Skill: zori-crew"), "{rendered}");
    assert!(rendered.contains("CUSTOM_CREW_SKILL_MARKER"), "{rendered}");

    let _ = std::fs::remove_dir_all(&skills_root);
    let _ = std::fs::remove_dir_all(&run_dir);
}

// --------------------------------------------------------------------------
// 3. Non-invasive changes.diff on dirty Git repo (ignoring target/ & env spoof)
// --------------------------------------------------------------------------

#[test]
fn crew_diff_captures_only_invocation_edits_in_dirty_repo() {
    let dir = temp_dir("crew-diff");
    let repo = dir.join("repo");
    let attempt = dir.join("attempt");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&attempt).unwrap();

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(repo.join("tracked.txt"), "v1\n").unwrap();
    std::fs::write(repo.join("staged.txt"), "base\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);

    // Make the repo dirty BEFORE the invocation: staged edit + untracked user file + target/.
    std::fs::write(repo.join("staged.txt"), "user-staged-edit\n").unwrap();
    git(&["add", "staged.txt"]);
    std::fs::write(repo.join("user-untracked.txt"), "keep-out-of-diff\n").unwrap();
    std::fs::create_dir_all(repo.join("target/debug")).unwrap();
    std::fs::write(repo.join("target/debug/pre.o"), "bin").unwrap();
    let real_index_before = std::fs::read(repo.join(".git/index")).unwrap();

    // A repo-local hook must not run on behalf of the snapshot.
    let hook_marker = dir.join("hook-ran");
    std::fs::create_dir_all(repo.join(".git/hooks")).unwrap();
    std::fs::write(
        repo.join(".git/hooks/post-index-change"),
        format!("#!/bin/sh\ntouch '{}'\n", hook_marker.display()),
    )
    .unwrap();
    git(&["config", "core.hooksPath", ".git/hooks"]);

    // Capture pre snapshot.
    let pre = capture_pre_snapshot(&repo, &attempt)
        .unwrap()
        .expect("git repo detected");

    // Simulate agent work: edit tracked.txt, create agent-new.txt, and write to target/.
    std::fs::write(repo.join("tracked.txt"), "v1\nagent-line\n").unwrap();
    std::fs::write(repo.join("agent-new.txt"), "hello from agent\n").unwrap();
    std::fs::write(repo.join("target/debug/post.o"), "generated-junk").unwrap();

    let captured = capture_post_diff(&pre, &attempt)
        .unwrap()
        .expect("non-empty diff expected");
    let diff_text = std::fs::read_to_string(&captured.diff_path).unwrap();
    assert!(diff_text.contains("agent-line"), "{diff_text}");
    assert!(diff_text.contains("agent-new.txt"), "{diff_text}");
    assert!(
        !diff_text.contains("user-staged-edit"),
        "pre-existing staged edit must not leak into changes.diff: {diff_text}"
    );
    assert!(
        !diff_text.contains("user-untracked.txt"),
        "pre-existing untracked file must not leak into changes.diff: {diff_text}"
    );
    assert!(
        !diff_text.contains("target/debug/post.o"),
        "generated target/ files must be excluded: {diff_text}"
    );
    assert_eq!(captured.stat.files, 2);
    assert!(captured.stat_path.is_file());
    assert!(
        !attempt.join("pre.index").exists(),
        "pre.index must be cleaned up"
    );
    assert!(
        !attempt.join("post.index").exists(),
        "post.index must be cleaned up"
    );

    let real_index_after = std::fs::read(repo.join(".git/index")).unwrap();
    assert_eq!(
        real_index_before, real_index_after,
        "real .git/index must not be modified by crew diff capture"
    );
    assert!(
        !hook_marker.exists(),
        "the repo's post-index-change hook must not run during a crew snapshot"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------------------
// 4. Scheduler: max_parallel=2 default, cwd RwLock + read_only
// --------------------------------------------------------------------------

#[tokio::test]
async fn scheduler_enforces_crew_default_max_parallel_2_and_cwd_rwlock() {
    let dir = temp_dir("sched-locks");
    let work_a = dir.join("work-a");
    let work_b = dir.join("work-b");
    let log_dir = dir.join("events");
    std::fs::create_dir_all(&work_a).unwrap();
    std::fs::create_dir_all(&work_b).unwrap();
    std::fs::create_dir_all(&log_dir).unwrap();

    // Script records start/end timestamps & concurrent count into log_dir.
    let script = format!(
        "ID=\"$ZORI_NODE_ID\"; \
         touch \"{0}/active.$ID\"; \
         CNT=$(ls \"{0}\"/active.* 2>/dev/null | wc -l); \
         echo \"$CNT\" >> \"{0}/concurrency.log\"; \
         sleep 0.25; \
         rm -f \"{0}/active.$ID\"; \
         echo \"done-$ID\"",
        log_dir.display()
    );

    // 4 read-only members in the same cwd, with flow.max_parallel = None and crew.max_parallel = None:
    // Crew default max_parallel = 2 must cap concurrent active executions at 2!
    let mut flow = crew_flow(
        "parallel-cap",
        Some(work_a.clone()),
        vec![
            crew_task("m1", "probe", Some("R1"), true),
            crew_task("m2", "probe", Some("R2"), true),
            crew_task("m3", "probe", Some("R3"), true),
            crew_task("m4", "probe", Some("R4"), true),
        ],
    );
    flow.harnesses.insert("probe".into(), sh_override(&script));

    let run_dir = dir.join("run-cap");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());

    coord
        .send_user_message(
            vec!["m1".into(), "m2".into(), "m3".into(), "m4".into()],
            "go".into(),
            None,
            false,
        )
        .unwrap();

    wait_until(Duration::from_secs(10), || {
        emitter.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.invocations
                    .iter()
                    .all(|i| i.status == InvocationStatus::Done)
            })
        })
    })
    .await;

    let counts: Vec<usize> = std::fs::read_to_string(log_dir.join("concurrency.log"))
        .unwrap()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    let max_seen = counts.iter().copied().max().unwrap_or(0);
    assert_eq!(
        max_seen, 2,
        "crew default max_parallel=2 must allow 2 concurrent readers but never >2 (saw {:?})",
        counts
    );
    // Read-only members must not produce changes.diff.
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert!(!crew.artifacts.values().any(|a| a.kind == "diff"));
    });

    tracked.shutdown();
    let _ = bg.await;

    // Now test 2 writers in the SAME cwd -> strictly serialized (max_seen == 1).
    let log_dir2 = dir.join("events-writers");
    std::fs::create_dir_all(&log_dir2).unwrap();
    let script2 = format!(
        "ID=\"$ZORI_NODE_ID\"; \
         touch \"{0}/active.$ID\"; \
         CNT=$(ls \"{0}\"/active.* 2>/dev/null | wc -l); \
         echo \"$CNT\" >> \"{0}/concurrency.log\"; \
         sleep 0.25; \
         rm -f \"{0}/active.$ID\"; \
         echo \"wrote-$ID\"",
        log_dir2.display()
    );
    let mut flow2 = crew_flow(
        "writer-lock",
        Some(work_a.clone()),
        vec![
            crew_task("w1", "probe", Some("W1"), false),
            crew_task("w2", "probe", Some("W2"), false),
        ],
    );
    flow2
        .harnesses
        .insert("probe".into(), sh_override(&script2));
    let run_dir2 = dir.join("run-writers");
    let (emitter2, tracked2, coord2) = build_crew_runtime(flow2, &run_dir2);
    let bg2 = tokio::spawn(coord2.clone().run_loop());

    coord2
        .send_user_message(vec!["w1".into(), "w2".into()], "write".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(10), || {
        emitter2.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.invocations
                    .iter()
                    .all(|i| i.status == InvocationStatus::Done)
            })
        })
    })
    .await;
    let counts2: Vec<usize> = std::fs::read_to_string(log_dir2.join("concurrency.log"))
        .unwrap()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    assert_eq!(
        counts2.iter().copied().max().unwrap_or(0),
        1,
        "two writers in the same cwd must be serialized (saw {:?})",
        counts2
    );
    tracked2.shutdown();
    let _ = bg2.await;

    // Two writers in DIFFERENT cwds -> run in parallel (max_seen == 2).
    let log_dir3 = dir.join("events-diff-cwd");
    std::fs::create_dir_all(&log_dir3).unwrap();
    let script3 = format!(
        "ID=\"$ZORI_NODE_ID\"; \
         touch \"{0}/active.$ID\"; \
         CNT=$(ls \"{0}\"/active.* 2>/dev/null | wc -l); \
         echo \"$CNT\" >> \"{0}/concurrency.log\"; \
         sleep 0.25; \
         rm -f \"{0}/active.$ID\"; \
         echo \"wrote-$ID\"",
        log_dir3.display()
    );
    let mut t_a = crew_task("wa", "probe", Some("WA"), false);
    t_a.cwd = Some(work_a.clone());
    let mut t_b = crew_task("wb", "probe", Some("WB"), false);
    t_b.cwd = Some(work_b.clone());
    let mut flow3 = crew_flow("diff-cwd", None, vec![t_a, t_b]);
    flow3
        .harnesses
        .insert("probe".into(), sh_override(&script3));
    let run_dir3 = dir.join("run-diff-cwd");
    let (emitter3, tracked3, coord3) = build_crew_runtime(flow3, &run_dir3);
    let bg3 = tokio::spawn(coord3.clone().run_loop());
    coord3
        .send_user_message(vec!["wa".into(), "wb".into()], "write".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(10), || {
        emitter3.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.invocations
                    .iter()
                    .all(|i| i.status == InvocationStatus::Done)
            })
        })
    })
    .await;
    let counts3: Vec<usize> = std::fs::read_to_string(log_dir3.join("concurrency.log"))
        .unwrap()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect();
    assert_eq!(
        counts3.iter().copied().max().unwrap_or(0),
        2,
        "two writers in different cwds should run concurrently (saw {:?})",
        counts3
    );
    tracked3.shutdown();
    let _ = bg3.await;
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------------------
// 5. Read-only fallback rule & output.md truncation threshold (Decision #3 & #5)
// --------------------------------------------------------------------------

#[test]
fn read_only_flag_and_output_md_truncation_decisions() {
    let mut flow = crew_flow("ro-test", None, vec![]);
    flow.permission_mode = Some(PermissionMode::Plan);

    // `pi` has empty permission_modes -> NOT read-only unless explicit `task.read_only: true`.
    let pi_conn = crate::connectors::resolve("pi", None).unwrap();
    assert!(pi_conn.permission_modes.is_empty());
    let t_pi_rw = crew_task("p1", "pi", None, false);
    let t_pi_ro = crew_task("p2", "pi", None, true);
    assert!(!is_member_read_only(&flow, &t_pi_rw, &pi_conn));
    assert!(is_member_read_only(&flow, &t_pi_ro, &pi_conn));

    // `codex` declares permission_modes -> inherits Plan as read-only even with read_only=false.
    let codex_conn = crate::connectors::resolve("codex", None).unwrap();
    assert!(!codex_conn.permission_modes.is_empty());
    let t_codex = crew_task("c1", "codex", None, false);
    assert!(is_member_read_only(&flow, &t_codex, &codex_conn));

    // Decision #5: truncation threshold ~1500 chars.
    let short = "short answer";
    let (s_body, s_trunc) = truncate_chat_summary(short, CHAT_SUMMARY_MAX_CHARS);
    assert_eq!(s_body, short);
    assert!(!s_trunc);

    let long = "a".repeat(CHAT_SUMMARY_MAX_CHARS + 200);
    let (l_body, l_trunc) = truncate_chat_summary(&long, CHAT_SUMMARY_MAX_CHARS);
    assert!(l_trunc);
    assert!(l_body.contains("output.md"));
}

// --------------------------------------------------------------------------
// 6. Ask/handoff/fan-out reserve, cycle detection, remove member, pause/stop
// --------------------------------------------------------------------------

#[test]
fn fanout_ask_budget_reserve_cycle_detection_and_member_removal() {
    let dir = temp_dir("ask-budget");
    let mut flow = crew_flow(
        "budget-crew",
        None,
        vec![
            crew_task("alice", "echo", Some("Architect"), true),
            crew_task("bob", "echo", Some("Backend"), false),
            crew_task("carol", "echo", Some("QA"), true),
        ],
    );
    // Limit = 3: fan-out ask to 2 targets (bob + carol) uses 2 + reserves 1 = 3 -> ALLOWED!
    // A second ask in the same chain would exceed 3 -> 409 budget_exhausted!
    flow.crew = Some(CrewConfig {
        max_autonomous_hops: Some(3),
        max_ask_depth: Some(2),
        ..Default::default()
    });
    let (emitter, tracked, coord) = build_crew_runtime(flow, &dir);

    let (_msg, chain, invs) = coord
        .send_user_message(vec!["alice".into()], "plan".into(), None, false)
        .unwrap();
    let alice_inv = invs[0].id.clone();

    // Simulate alice actively running.
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.queues.get_mut("alice").unwrap().clear();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::Running;
        st.nodes.get_mut("alice").unwrap().status = TaskStatus::Running;
    });

    let alice_claims = AgentClaims {
        run_id: emitter.persistence_snapshot().run_id,
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(alice_inv.clone()),
    };

    // Self-target rejected with 400 self_target.
    let self_err = coord
        .agent_say(
            &alice_claims,
            vec!["alice".into()],
            CrewMessageKind::Ask,
            "self?".into(),
            vec![],
        )
        .unwrap_err();
    assert_eq!(self_err.code(), "self_target");

    // Fan-out ask to bob + carol (N=2 + reserve 1 = 3 <= 3) succeeds!
    let res = coord
        .agent_say(
            &alice_claims,
            vec!["bob".into(), "carol".into()],
            CrewMessageKind::Ask,
            "check both".into(),
            vec![],
        )
        .unwrap();
    assert_eq!(res.invocations.len(), 2);
    assert_eq!(res.ask_waits.len(), 2);
    assert_eq!(res.chain_hops_used, 2);
    emitter.read(|st| {
        let ch = &st.crew.as_ref().unwrap().chains[&chain.id];
        assert_eq!(ch.autonomous_hops_used, 2);
        assert_eq!(ch.reserved_ask_resumes, 1);
    });

    // Simulate bob running and attempting to ask alice back -> 409 cycle_detected!
    let bob_inv = res.invocations[0].id.clone();
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::WaitingReply;
        st.nodes.get_mut("alice").unwrap().status = TaskStatus::Done;
        crew.invocation_mut(&bob_inv).unwrap().status = InvocationStatus::Running;
        st.nodes.get_mut("bob").unwrap().status = TaskStatus::Running;
    });
    let bob_claims = AgentClaims {
        run_id: emitter.persistence_snapshot().run_id,
        node_id: "bob".into(),
        scopes: AgentScope::crew(),
        depth: 1,
        invocation_id: Some(bob_inv.clone()),
    };
    let cyc_err = coord
        .agent_say(
            &bob_claims,
            vec!["alice".into()],
            CrewMessageKind::Ask,
            "ask back".into(),
            vec![],
        )
        .unwrap_err();
    assert_eq!(cyc_err.code(), "cycle_detected");

    // Bob attempting to ask carol -> exceeds budget (used=2 + reserved=1 + 1 + 1 = 5 > 3) -> budget_exhausted!
    let bud_err = coord
        .agent_say(
            &bob_claims,
            vec!["carol".into()],
            CrewMessageKind::Ask,
            "over budget".into(),
            vec![],
        )
        .unwrap_err();
    assert_eq!(bud_err.code(), "budget_exhausted");

    // The chain is now BudgetExhausted: a retried autonomous hop is rejected
    // at once and must NOT post a second "limit reached" system message, while
    // bob may still finish his own turn with a plain result.
    let limit_notices = |st: &crate::state::RunState| {
        st.crew
            .as_ref()
            .unwrap()
            .messages
            .iter()
            .filter(|m| m.kind == CrewMessageKind::System && m.body.contains("лимит автономных"))
            .count()
    };
    let notices_before = emitter.read(limit_notices);
    assert_eq!(notices_before, 1);
    for _ in 0..3 {
        let again = coord
            .agent_say(
                &bob_claims,
                vec!["carol".into()],
                CrewMessageKind::Ask,
                "still over budget".into(),
                vec![],
            )
            .unwrap_err();
        assert_eq!(again.code(), "budget_exhausted");
    }
    assert_eq!(
        emitter.read(limit_notices),
        notices_before,
        "a retried hop in an exhausted chain must not repeat the system notice"
    );
    coord
        .agent_say(
            &bob_claims,
            vec![],
            CrewMessageKind::Result,
            "giving up on the ask".into(),
            vec![],
        )
        .expect("a member can still end its turn in an exhausted chain");

    // Test removing asker `alice` while in `WaitingReply` (with TaskStatus::Done):
    // both open AskWaits become Cancelled, reserved_ask_resumes drops to 0, no AskResume is created!
    emitter.mutate_control(|st| {
        st.nodes.remove("alice");
        handle_members_removed(&tracked, st, &["alice".to_string()]);
    });
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert_eq!(
            crew.invocation(&alice_inv).unwrap().status,
            InvocationStatus::Cancelled
        );
        assert!(crew
            .ask_waits
            .values()
            .all(|w| w.status == AskWaitStatus::Cancelled));
        assert_eq!(crew.chains[&chain.id].reserved_ask_resumes, 0);
        assert!(!crew
            .invocations
            .iter()
            .any(|i| i.trigger == InvocationTrigger::AskResume));
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn removing_target_member_resumes_waiting_asker_with_notification() {
    let dir = temp_dir("remove-target");
    let flow = crew_flow(
        "remove-target-crew",
        None,
        vec![
            crew_task("alice", "echo", Some("A"), true),
            crew_task("bob", "echo", Some("B"), true),
        ],
    );
    let (emitter, tracked, coord) = build_crew_runtime(flow, &dir);
    let (_msg, _chain, invs) = coord
        .send_user_message(vec!["alice".into()], "start".into(), None, false)
        .unwrap();
    let alice_inv = invs[0].id.clone();
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.queues.get_mut("alice").unwrap().clear();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::Running;
    });
    let alice_claims = AgentClaims {
        run_id: emitter.persistence_snapshot().run_id,
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(alice_inv.clone()),
    };
    coord
        .agent_say(
            &alice_claims,
            vec!["bob".into()],
            CrewMessageKind::Ask,
            "need help".into(),
            vec![],
        )
        .unwrap();
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::WaitingReply;
        st.nodes.get_mut("alice").unwrap().status = TaskStatus::Done;
        // Remove target `bob` while queued.
        st.nodes.remove("bob");
        handle_members_removed(&tracked, st, &["bob".to_string()]);
    });

    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        let w = crew.ask_waits.values().next().unwrap();
        assert_eq!(w.status, AskWaitStatus::Cancelled);
        assert!(w
            .reply_summary
            .as_deref()
            .unwrap_or("")
            .contains("@bob was removed from the crew"));
        // Alice should have an AskResume queued at head of her queue!
        let head = crew.queues.get("alice").and_then(|q| q.first()).unwrap();
        let resume_inv = crew.invocation(head).unwrap();
        assert_eq!(resume_inv.trigger, InvocationTrigger::AskResume);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn handoff_loop_detection_and_ask_handoff_transfer() {
    let dir = temp_dir("handoff-test");
    let flow = crew_flow(
        "handoff-crew",
        None,
        vec![
            crew_task("alice", "echo", Some("A"), true),
            crew_task("bob", "echo", Some("B"), true),
            crew_task("carol", "echo", Some("C"), true),
        ],
    );
    let (emitter, _tracked, coord) = build_crew_runtime(flow, &dir);
    let (_msg, _chain, invs) = coord
        .send_user_message(vec!["alice".into()], "go".into(), None, false)
        .unwrap();
    let alice_inv = invs[0].id.clone();
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.queues.get_mut("alice").unwrap().clear();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::Running;
    });
    let run_id = emitter.persistence_snapshot().run_id;
    let alice_claims = AgentClaims {
        run_id: run_id.clone(),
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(alice_inv.clone()),
    };
    let ask_res = coord
        .agent_say(
            &alice_claims,
            vec!["bob".into()],
            CrewMessageKind::Ask,
            "q".into(),
            vec![],
        )
        .unwrap();
    let bob_inv = ask_res.invocations[0].id.clone();
    let ask_id = ask_res.ask_waits[0].id.clone();

    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::WaitingReply;
        crew.invocation_mut(&bob_inv).unwrap().status = InvocationStatus::Running;
    });
    let bob_claims = AgentClaims {
        run_id: run_id.clone(),
        node_id: "bob".into(),
        scopes: AgentScope::crew(),
        depth: 1,
        invocation_id: Some(bob_inv.clone()),
    };
    // Multi-target handoff under an open ask is rejected (400 multi_handoff_under_ask).
    let multi_err = coord
        .agent_say(
            &bob_claims,
            vec!["carol".into(), "alice".into()],
            CrewMessageKind::Handoff,
            "split".into(),
            vec![],
        )
        .unwrap_err();
    assert_eq!(multi_err.code(), "multi_handoff_under_ask");

    // Single-target handoff transfers fulfills_ask_id to carol!
    let ho_res = coord
        .agent_say(
            &bob_claims,
            vec!["carol".into()],
            CrewMessageKind::Handoff,
            "carol please handle".into(),
            vec![],
        )
        .unwrap();
    let carol_inv = &ho_res.invocations[0];
    assert_eq!(carol_inv.fulfills_ask_id.as_deref(), Some(ask_id.as_str()));
    emitter.read(|st| {
        let w = &st.crew.as_ref().unwrap().ask_waits[&ask_id];
        assert_eq!(w.target_member, "carol");
        assert_eq!(w.target_invocation, carol_inv.id);
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn restart_recovery_preserves_sessions_and_auto_pauses_unfinished_work() {
    let dir = temp_dir("restart-recover");
    let flow = crew_flow(
        "restart-crew",
        None,
        vec![
            crew_task("alice", "echo", Some("Architect"), true),
            crew_task("bob", "echo", Some("Backend"), false),
        ],
    );
    let (emitter, _tracked, coord) = build_crew_runtime(flow.clone(), &dir);
    let (_msg, _chain, invs) = coord
        .send_user_message(vec!["alice".into()], "work".into(), None, false)
        .unwrap();
    let alice_inv = invs[0].id.clone();

    emitter.mutate_control(|st| {
        st.nodes.get_mut("alice").unwrap().status = TaskStatus::Running;
        st.nodes.get_mut("alice").unwrap().session = Some(SessionRef::Echo);
        st.nodes.get_mut("bob").unwrap().status = TaskStatus::Done;
        st.nodes.get_mut("bob").unwrap().session = Some(SessionRef::Echo);
        let crew = st.crew.as_mut().unwrap();
        crew.queues.get_mut("alice").unwrap().clear();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::Running;
    });

    let mut snap = emitter.persistence_snapshot();
    let changed = recover_crew_on_load(&mut snap, &flow, 9999);
    assert!(changed);
    assert_eq!(snap.nodes["alice"].status, TaskStatus::Stopped);
    assert!(snap.nodes["alice"].session.is_some());
    assert_eq!(snap.nodes["bob"].status, TaskStatus::Done);
    assert!(snap.nodes["bob"].session.is_some());
    let crew = snap.crew.as_ref().unwrap();
    assert!(
        crew.auto_paused,
        "unfinished work after crash must auto-pause"
    );
    assert_eq!(
        crew.invocation(&alice_inv).unwrap().status,
        InvocationStatus::Stopped
    );
    assert!(crew
        .messages
        .iter()
        .any(|m| m.kind == CrewMessageKind::System && m.body.contains("перезапущен")));

    // Graceful shutdown may already have marked the running invocation Stopped
    // before persistence. The still-active chain alone must therefore be
    // enough to auto-pause the recovered crew (Decision #1).
    let mut settled_snap = emitter.persistence_snapshot();
    {
        let crew = settled_snap.crew.as_mut().unwrap();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::Stopped;
        assert!(crew
            .chains
            .values()
            .any(|c| c.status == ChainStatus::Active));
    }
    assert!(recover_crew_on_load(&mut settled_snap, &flow, 10000));
    assert!(
        settled_snap.crew.as_ref().unwrap().auto_paused,
        "an active chain must auto-pause even when shutdown already stopped its invocation"
    );

    // Graceful shutdown uses the same rule before interrupted invocations can
    // be finalized as ordinary terminal results, and recovery explains it once.
    settle_crew_shutdown(&emitter, 10001);
    let mut graceful_snap = emitter.persistence_snapshot();
    assert!(graceful_snap.crew.as_ref().unwrap().auto_paused);
    assert!(recover_crew_on_load(&mut graceful_snap, &flow, 10002));
    let notices = graceful_snap
        .crew
        .as_ref()
        .unwrap()
        .messages
        .iter()
        .filter(|m| {
            m.kind == CrewMessageKind::System
                && m.body.contains("автокоммуникация поставлена на паузу")
        })
        .count();
    assert_eq!(notices, 1);
    let notice_count_before = notices;
    let mut reloaded = graceful_snap.clone();
    let _ = recover_crew_on_load(&mut reloaded, &flow, 10003);
    let notices_after_second_load = reloaded
        .crew
        .as_ref()
        .unwrap()
        .messages
        .iter()
        .filter(|m| {
            m.kind == CrewMessageKind::System
                && m.body.contains("автокоммуникация поставлена на паузу")
        })
        .count();
    assert_eq!(notices_after_second_load, notice_count_before);

    // ...but the dedup looks at the tail only: once the operator resumed and
    // chatted, the next crash is a new interruption and gets a fresh notice.
    let mut crashed_again = reloaded.clone();
    {
        let crew = crashed_again.crew.as_mut().unwrap();
        crew.auto_paused = false;
        let seq = crew.alloc_seq();
        crew.messages.push(CrewMessage {
            id: format!("msg-{seq}"),
            seq,
            author: "user".into(),
            to: vec!["alice".into()],
            reply_to: None,
            kind: CrewMessageKind::User,
            body: "resumed by operator".into(),
            artifacts: Vec::new(),
            invocation: None,
            chain_id: "system".into(),
            created_at: 10004,
            metrics: None,
        });
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::Running;
    }
    crashed_again.nodes.get_mut("alice").unwrap().status = TaskStatus::Running;
    assert!(recover_crew_on_load(&mut crashed_again, &flow, 10005));
    let notices_after_third_load = crashed_again
        .crew
        .as_ref()
        .unwrap()
        .messages
        .iter()
        .filter(|m| {
            m.kind == CrewMessageKind::System
                && m.body.contains("автокоммуникация поставлена на паузу")
        })
        .count();
    assert_eq!(notices_after_third_load, notice_count_before + 1);

    // Once the operator resumes and no work remains unfinished, the historical
    // shutdown error is just history: a later clean restart must not pause the
    // standing crew again.
    {
        let crew = reloaded.crew.as_mut().unwrap();
        crew.auto_paused = false;
        for chain in crew.chains.values_mut() {
            if chain.status == ChainStatus::Active {
                chain.status = ChainStatus::Stopped;
            }
        }
    }
    let mut clean_reload = reloaded.clone();
    let _ = recover_crew_on_load(&mut clean_reload, &flow, 10004);
    assert!(
        !clean_reload.crew.as_ref().unwrap().auto_paused,
        "settled historical shutdown errors must not re-pause later restarts"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn echo_member_end_to_end_and_output_md_chip_decision() {
    let dir = temp_dir("echo-e2e");
    let flow = crew_flow(
        "echo-crew",
        None,
        vec![crew_task("alice", "echo", Some("Architect"), true)],
    );
    let (emitter, tracked, coord) = build_crew_runtime(flow, &dir);
    let bg = tokio::spawn(coord.clone().run_loop());

    // 1) Short turn (echoes full prompt -> prompt > 1500 chars because of zori-crew skill!
    //    So output.md chip IS attached to msg.artifacts AND output.md is on disk).
    let (_m1, _c1, invs1) = coord
        .send_user_message(vec!["alice".into()], "hello crew".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs1[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    // 2) Second turn resumes Echo session with compact delta (< 1500 chars -> output.md
    //    is written on disk & in inv.artifacts, but NOT in msg.artifacts per Decision #5!).
    let (_m2, _c2, invs2) = coord
        .send_user_message(vec!["alice".into()], "short follow-up".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs2[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        // Turn 1 had full prompt + zori-crew skill (> 1500 chars) -> truncated + output.md chip!
        let inv1 = crew.invocation(&invs1[0].id).unwrap();
        let msg1 = crew.message(inv1.result_message.as_ref().unwrap()).unwrap();
        assert!(msg1.body.contains("output.md"));
        assert!(
            !msg1.artifacts.is_empty(),
            "truncated message must attach output.md"
        );

        // Turn 2 had compact resume delta (< 1500 chars) -> NOT truncated, NO output.md chip in chat,
        // while output.md still exists on disk and in inv2.artifacts!
        let inv2 = crew.invocation(&invs2[0].id).unwrap();
        let msg2 = crew.message(inv2.result_message.as_ref().unwrap()).unwrap();
        assert!(msg2.body.contains("# Incoming crew message"));
        assert!(msg2.body.contains("short follow-up"));
        assert!(
            msg2.artifacts.is_empty(),
            "short message must not attach output.md chip in chat (Decision #5)"
        );
        assert!(
            !inv2.artifacts.is_empty(),
            "output.md must still be registered on inv2.artifacts"
        );
        let art = &crew.artifacts[&inv2.artifacts[0]];
        assert_eq!(art.name, "output.md");
        assert!(dir.join(&art.path).is_file());

        // Attempt spans recorded with nonces and distinct turn slices!
        let node = &st.nodes["alice"];
        assert_eq!(node.attempts.len(), 2);
        assert!(node.attempts[0].nonce.is_some());
        assert!(node.attempts[1].nonce.is_some());
        assert_ne!(node.attempts[0].nonce, node.attempts[1].nonce);
        assert_eq!(
            node.attempts[0].invocation_id.as_deref(),
            Some(invs1[0].id.as_str())
        );
        assert_eq!(
            node.attempts[1].invocation_id.as_deref(),
            Some(invs2[0].id.as_str())
        );
        assert!(node.attempts[0].turn_end.unwrap() <= node.attempts[1].turn_start.unwrap());
    });

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pause_gates_autonomous_hops_until_resumed_and_stop_chain_cancels() {
    let dir = temp_dir("pause-stop");
    let mut flow = crew_flow(
        "pause-crew",
        None,
        vec![
            crew_task("alice", "echo", Some("A"), true),
            crew_task("bob", "echo", Some("B"), true),
        ],
    );
    flow.crew = Some(CrewConfig {
        auto_paused: true,
        ..Default::default()
    });
    let (emitter, tracked, coord) = build_crew_runtime(flow, &dir);
    let bg = tokio::spawn(coord.clone().run_loop());

    // User message still runs even when auto_paused=true.
    let (_m, chain, invs) = coord
        .send_user_message(vec!["alice".into()], "hi".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    // Simulate an autonomous ask while paused -> stays Queued with paused_by_gate=true.
    let (_m2, chain2, invs2) = coord
        .send_user_message(vec!["alice".into()], "trigger".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs2[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    let fake_inv = invs2[0].id.clone();
    emitter.mutate_control(|st| {
        st.crew
            .as_mut()
            .unwrap()
            .invocation_mut(&fake_inv)
            .unwrap()
            .status = InvocationStatus::Running;
        st.crew
            .as_mut()
            .unwrap()
            .chains
            .get_mut(&chain2.id)
            .unwrap()
            .status = ChainStatus::Active;
    });
    let claims = AgentClaims {
        run_id: emitter.persistence_snapshot().run_id,
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(fake_inv.clone()),
    };
    let say_res = coord
        .agent_say(
            &claims,
            vec!["bob".into()],
            CrewMessageKind::Ask,
            "wait while paused".into(),
            vec![],
        )
        .unwrap();
    assert!(say_res.paused);
    let bob_inv_id = say_res.invocations[0].id.clone();
    emitter.mutate_control(|st| {
        st.crew
            .as_mut()
            .unwrap()
            .invocation_mut(&fake_inv)
            .unwrap()
            .status = InvocationStatus::WaitingReply;
    });

    // Give dispatcher a moment; bob must remain Queued because auto_paused=true.
    tokio::time::sleep(Duration::from_millis(120)).await;
    emitter.read(|st| {
        let inv = st.crew.as_ref().unwrap().invocation(&bob_inv_id).unwrap();
        assert_eq!(inv.status, InvocationStatus::Queued);
        assert!(inv.paused_by_gate);
    });

    // Stop chain2 -> cancels queued bob invocation and marks chain Stopped.
    let (stopped_ch, stopped_ids) = coord.stop_chain(&chain2.id).unwrap();
    assert_eq!(stopped_ch.status, ChainStatus::Stopped);
    assert!(stopped_ids.contains(&bob_inv_id));

    // Resume clears auto_paused.
    let (paused, _, _) = coord.set_paused(false).unwrap();
    assert!(!paused);
    let _ = chain;

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stateless_transcript_chat_harness_gets_rolling_own_history() {
    let dir = temp_dir("stateless-rolling");
    let mut flow = crew_flow(
        "stateless-crew",
        None,
        vec![crew_task("bot", "plain-sh", Some("Helper"), true)],
    );
    let mut ov = sh_override("cat");
    ov.transcript_chat = Some(true);
    flow.harnesses.insert("plain-sh".into(), ov);

    let (emitter, tracked, coord) = build_crew_runtime(flow.clone(), &dir);
    // Verify resumable == false on TaskNode and compact_node_json.
    emitter.read(|st| {
        assert_eq!(st.nodes["bot"].resumable, Some(false));
        let compact = crate::state::compact_node_json(st, &st.nodes["bot"]);
        assert_eq!(compact["resumable"], serde_json::json!(false));
    });

    let bg = tokio::spawn(coord.clone().run_loop());
    let (_m1, _c1, i1) = coord
        .send_user_message(vec!["bot".into()], "first-task-marker".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&i1[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    let (_m2, _c2, i2) = coord
        .send_user_message(vec!["bot".into()], "second-task-marker".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&i2[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    // On turn 2, stateless harness receives `# Recent own history` (NOT recursive Transcript replay!).
    emitter.read(|st| {
        let inv2 = st.crew.as_ref().unwrap().invocation(&i2[0].id).unwrap();
        let nonce2 = inv2.attempt_nonce.as_deref().unwrap();
        let prompt2 =
            std::fs::read_to_string(dir.join("tasks/bot").join(nonce2).join("prompt.txt")).unwrap();
        assert!(
            prompt2.contains("# Recent own history"),
            "stateless harness should receive Crew rolling history: {prompt2}"
        );
        assert!(
            !prompt2.contains("# Previous assistant reply"),
            "stateless Crew harness must NOT use unbounded Pipeline Transcript-replay"
        );
        assert!(prompt2.contains("second-task-marker"));
    });

    // Reset session keeps history and attempts intact.
    coord.reset_member_session("bot").unwrap();
    emitter.read(|st| {
        assert!(st.nodes["bot"].session.is_none());
        assert_eq!(st.nodes["bot"].attempts.len(), 2);
    });

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn stateless_operator_answer_is_reinserted_into_fresh_crew_prompt() {
    let dir = temp_dir("stateless-operator-answer");
    let marker = dir.join("asked-once");
    let mut flow = crew_flow(
        "operator-answer-crew",
        None,
        vec![crew_task("bot", "ask-sh", Some("Helper"), true)],
    );
    let mut ov = sh_override(&format!(
        "if [ ! -f {} ]; then touch {}; echo 'ASK: continue?'; else cat | grep -E '# Operator answer|operator-approved-42' || echo operator-answer-missing; fi",
        marker.display(),
        marker.display()
    ));
    ov.transcript_chat = Some(true);
    flow.harnesses.insert("ask-sh".into(), ov);

    let (emitter, tracked, coord) = build_crew_runtime(flow, &dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    let (_m, _c, invs) = coord
        .send_user_message(vec!["bot".into()], "needs-operator".into(), None, false)
        .unwrap();
    let inv_id = invs[0].id.clone();

    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| st.nodes["bot"].status == TaskStatus::Waiting)
    })
    .await;
    let question_id = emitter.read(|st| {
        st.nodes["bot"]
            .questions
            .iter()
            .find(|q| q.answer.is_none())
            .map(|q| q.id)
    });
    tracked
        .answer_question(&emitter, "bot", question_id, "operator-approved-42", None)
        .unwrap();

    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&inv_id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    emitter.read(|st| {
        let inv = st.crew.as_ref().unwrap().invocation(&inv_id).unwrap();
        let msg = st
            .crew
            .as_ref()
            .unwrap()
            .message(inv.result_message.as_ref().unwrap())
            .unwrap();
        assert!(
            msg.body.contains("# Operator answer"),
            "fresh stateless continuation must label the operator answer: {}",
            msg.body
        );
        assert!(
            msg.body.contains("operator-approved-42"),
            "fresh stateless continuation must contain the answer text: {}",
            msg.body
        );
    });

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn waiting_reply_prioritizes_ask_resume_ahead_of_new_incoming_messages() {
    let dir = temp_dir("waiting-reply-prio");
    let flow = crew_flow(
        "prio-crew",
        None,
        vec![
            crew_task("alice", "echo", Some("A"), true),
            crew_task("bob", "echo", Some("B"), true),
        ],
    );
    let (emitter, _tracked, coord) = build_crew_runtime(flow, &dir);
    let (_m1, _c1, invs1) = coord
        .send_user_message(vec!["alice".into()], "initial".into(), None, false)
        .unwrap();
    let alice_inv = invs1[0].id.clone();

    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.queues.get_mut("alice").unwrap().clear();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::Running;
    });
    let alice_claims = AgentClaims {
        run_id: emitter.persistence_snapshot().run_id,
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(alice_inv.clone()),
    };
    let ask_res = coord
        .agent_say(
            &alice_claims,
            vec!["bob".into()],
            CrewMessageKind::Ask,
            "check".into(),
            vec![],
        )
        .unwrap();
    let bob_inv = ask_res.invocations[0].id.clone();

    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.invocation_mut(&alice_inv).unwrap().status = InvocationStatus::WaitingReply;
        st.nodes.get_mut("alice").unwrap().status = TaskStatus::Done;
    });

    // While Alice is in WaitingReply, operator sends a new message to Alice.
    let (_m2, _c2, user_invs) = coord
        .send_user_message(vec!["alice".into()], "later task".into(), None, false)
        .unwrap();
    let user_inv_id = user_invs[0].id.clone();

    // Verify new user message waits behind WaitingReply (not dispatchable yet).
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert!(crew.has_waiting_reply("alice"));
        assert_eq!(crew.queues["alice"], vec![user_inv_id.clone()]);
    });

    // When Bob's invocation finishes (via stop_invocation simulating settlement),
    // Alice's AskResume is inserted at the HEAD of Alice's queue ahead of `user_inv_id`!
    coord.stop_invocation(&bob_inv).unwrap();
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert_eq!(crew.queues["alice"].len(), 2);
        let head_inv = crew.invocation(&crew.queues["alice"][0]).unwrap();
        assert_eq!(head_inv.trigger, InvocationTrigger::AskResume);
        assert_eq!(crew.queues["alice"][1], user_inv_id);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn zori_invocation_id_is_scrubbed_in_pipeline_and_injected_in_crew() {
    let dir = temp_dir("env-scrub");
    let script = "printf 'INV=%s\\n' \"${ZORI_INVOCATION_ID:-UNSET}\"";

    // 1. Pipeline run with spoofed ZORI_INVOCATION_ID in task.env -> MUST be scrubbed to UNSET!
    let mut pipe_task = crew_task("p", "envprobe", None, false);
    pipe_task.in_field = "probe".into();
    pipe_task.env.insert(
        crate::control::ENV_INVOCATION_ID.into(),
        "spoofed-inv".into(),
    );
    let mut pipe_flow = crew_flow("pipe-env", None, vec![pipe_task]);
    pipe_flow.mode = FlowMode::Pipeline;
    pipe_flow
        .harnesses
        .insert("envprobe".into(), sh_override(script));
    let pipe_dir = dir.join("pipe-run");
    let p = plan(&pipe_flow).unwrap();
    let tracked = TrackedRun::new(
        pipe_flow.clone(),
        p.clone(),
        &[],
        pipe_dir.clone(),
        pipe_dir.join("sessions"),
    )
    .unwrap()
    .with_external_shutdown();
    let st = RunState::new(
        "pipe-env-1".into(),
        "pipe-env".into(),
        pipe_dir.join("flow.yml"),
        Some(pipe_dir.clone()),
        p.levels,
        &[("p".into(), "envprobe".into(), None, false, vec![])],
    );
    let emitter = Emitter::new(st);
    tracked.run_all(&emitter).await;
    let out = emitter.try_snapshot_hydrating(["p"]).unwrap().nodes["p"]
        .output
        .clone();
    assert!(
        out.contains("INV=UNSET"),
        "expected scrubbed env in pipeline, got: {out}"
    );

    // 2. Crew run with spoofed ZORI_INVOCATION_ID in task.env -> overwritten with real inv-N!
    let mut c_task = crew_task("c", "envprobe", Some("Agent"), true);
    c_task.env.insert(
        crate::control::ENV_INVOCATION_ID.into(),
        "spoofed-inv".into(),
    );
    let mut c_flow = crew_flow("crew-env", None, vec![c_task]);
    c_flow
        .harnesses
        .insert("envprobe".into(), sh_override(script));
    let crew_dir = dir.join("crew-run");
    let (c_emitter, c_tracked, coord) = build_crew_runtime(c_flow, &crew_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    let (_m, _c, invs) = coord
        .send_user_message(vec!["c".into()], "go".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        c_emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    let expected = format!("INV={}", invs[0].id);
    let crew_out = c_emitter.try_snapshot_hydrating(["c"]).unwrap().nodes["c"]
        .output
        .clone();
    assert!(
        crew_out.contains(&expected),
        "expected real invocation id {expected} in crew env, got: {crew_out}"
    );
    c_tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn changes_diff_is_capped_at_line_boundary() {
    let raw: Vec<u8> = (0..20_000u32)
        .map(|i| format!("line {i:06} {:width$}\n", "", width = 500))
        .collect::<String>()
        .into_bytes();
    assert!(raw.len() > MAX_CHANGES_DIFF_BYTES);
    let capped = capped_changes_diff(&raw);
    assert!(capped.len() < raw.len());
    let text = String::from_utf8(capped).unwrap();
    let (body, notice) = text.rsplit_once("\n[truncated by Zori").unwrap();
    assert!(body.ends_with('\n'), "the cap cuts at a line boundary");
    assert!(body.len() <= MAX_CHANGES_DIFF_BYTES);
    assert!(
        raw.starts_with(body.as_bytes()),
        "the head of the diff is kept verbatim"
    );
    assert!(notice.contains(&format!("is {} bytes", raw.len())));

    let small = b"+a\n+b\n";
    assert_eq!(capped_changes_diff(small), small.to_vec());
}

#[tokio::test]
async fn native_resume_prompt_reports_roster_delta_since_last_turn() {
    let dir = temp_dir("roster-delta");
    let flow = crew_flow(
        "roster-crew",
        None,
        vec![
            crew_task("alice", "echo", Some("Architect"), true),
            crew_task("bob", "echo", Some("Backend"), false),
        ],
    );
    let (emitter, _tracked, coord) = build_crew_runtime(flow.clone(), &dir);
    let _bg = tokio::spawn(coord.clone().run_loop());
    let (_, _, first) = coord
        .send_user_message(vec!["alice".into()], "hello".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&first[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    let resume_prompt = |inv: &crate::crew::model::CrewInvocation| {
        emitter.read(|st| {
            let live = st.crew.as_ref().unwrap().invocation(&inv.id).unwrap();
            render_resume_prompt(st, &flow, live, "/tmp").unwrap()
        })
    };
    let second = coord
        .send_user_message(vec!["alice".into()], "again".into(), None, false)
        .unwrap()
        .2;
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&second[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    emitter.read(|st| {
        let prompt = render_resume_prompt(st, &flow, &second[0], "/tmp").unwrap();
        assert!(
            !prompt.contains("Team updates"),
            "an unchanged roster adds no section: {prompt}"
        );
    });
    let carol_id = "carol".to_string();

    // Operator edits the crew between alice's turns: bob changes role, carol joins.
    emitter.mutate_control(|st| {
        st.nodes.get_mut("bob").unwrap().role = Some("Reviewer".into());
        let mut carol = st.nodes["bob"].clone();
        carol.id.clone_from(&carol_id);
        carol.role = Some("QA".into());
        st.nodes.insert(carol_id.clone(), carol);
        let crew = st.crew.as_mut().unwrap();
        crew.queues.insert(carol_id.clone(), Vec::new());
    });
    let third = coord
        .send_user_message(vec!["alice".into()], "third".into(), None, false)
        .unwrap()
        .2;
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&third[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    let prompt = resume_prompt(&third[0]);
    assert!(prompt.contains("## Team updates"), "{prompt}");
    assert!(
        prompt.contains("- ~ @bob (Reviewer) (previously Backend)"),
        "{prompt}"
    );
    assert!(prompt.contains("- + @carol (QA)"), "{prompt}");
    assert!(!prompt.contains("- + @bob"), "{prompt}");

    emitter.mutate_control(|st| {
        st.nodes.remove("bob");
        st.crew.as_mut().unwrap().queues.remove("bob");
    });
    let fourth = coord
        .send_user_message(vec!["alice".into()], "fourth".into(), None, false)
        .unwrap()
        .2;
    wait_until(Duration::from_secs(5), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&fourth[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    let prompt = resume_prompt(&fourth[0]);
    assert!(prompt.contains("- - @bob (Reviewer)"), "{prompt}");
    let _ = std::fs::remove_dir_all(&dir);
}
