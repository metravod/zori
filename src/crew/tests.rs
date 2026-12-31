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
    AskWaitStatus, ChainStatus, CrewMessage, CrewMessageKind, CrewState, IntegrationBlocker,
    InvocationStatus, InvocationTrigger,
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
        allow_missing: vec![],
        failover: None,
        spawned_by: None,
        reviews: None,
        continues: None,
        optional: false,
        cwd: None,
        workspace: None,
        permission_mode: None,
        check: None,
        condition: None,
        arm: None,
        runs: vec![],
        run_conditions: BTreeMap::new(),
        check_repeats: None,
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
        failover: None,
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
    let diff_path = captured.diff_path.as_ref().expect("changes.diff written");
    let diff_text = std::fs::read_to_string(diff_path).unwrap();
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

fn git_ok(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git_stdout(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Base repo with one pre-existing upstream commit on branch `upstream` and
/// HEAD back at the pre-invocation commit. Returns `(dir, repo, attempt, upstream_oid)`.
fn upstream_merge_fixture(tag: &str) -> (PathBuf, PathBuf, PathBuf, String) {
    let dir = temp_dir(tag);
    let repo = dir.join("repo");
    let attempt = dir.join("attempt");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&attempt).unwrap();
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "user.email", "test@example.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    std::fs::write(repo.join("upstream.txt"), "before\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    let base_head = git_stdout(&repo, &["rev-parse", "HEAD"]);

    git_ok(&repo, &["checkout", "-q", "-b", "upstream"]);
    std::fs::write(repo.join("upstream.txt"), "before\nupstream-line\n").unwrap();
    std::fs::write(repo.join("upstream-only.txt"), "imported\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "upstream work"]);
    let upstream_oid = git_stdout(&repo, &["rev-parse", "HEAD"]);

    git_ok(&repo, &["checkout", "-q", &base_head]);
    (dir, repo, attempt, upstream_oid)
}

fn upstream_json(attempt: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(attempt.join("upstream.json")).unwrap()).unwrap()
}

#[test]
fn crew_diff_ff_upstream_import_has_empty_own_diff_and_upstream_json() {
    let (dir, repo, attempt, upstream_oid) = upstream_merge_fixture("crew-upstream-ff");
    let pre = capture_pre_snapshot(&repo, &attempt)
        .unwrap()
        .expect("git repo detected");

    git_ok(&repo, &["merge", "-q", "--ff-only", "upstream"]);

    let captured = capture_post_diff(&pre, &attempt)
        .unwrap()
        .expect("upstream metadata is captured even without own edits");
    let diff_path = captured
        .diff_path
        .as_ref()
        .expect("empty changes.diff written");
    assert_eq!(
        std::fs::read(diff_path).unwrap(),
        b"",
        "a pure fast-forward upstream import must produce no own-change diff"
    );
    let upstream = upstream_json(&attempt);
    assert_eq!(upstream["imported"].as_array().unwrap().len(), 1);
    assert_eq!(upstream["imported"][0], upstream_oid);
    assert_eq!(upstream["own_commits"].as_array().unwrap().len(), 0);
    assert!(!captured.stat.includes_upstream);
    assert_eq!(captured.stat.files, 0);
    assert_eq!(captured.stat.bytes, 0);
    assert!(
        captured
            .upstream
            .as_ref()
            .unwrap()
            .chat_marker()
            .contains("pulled 1 upstream commit"),
        "{}",
        captured.upstream.as_ref().unwrap().chat_marker()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_diff_upstream_merge_plus_edit_attributes_only_the_edit() {
    let (dir, repo, attempt, upstream_oid) = upstream_merge_fixture("crew-upstream-edit");
    // Real Crew workspaces are often dirty before the turn. Those files must
    // survive in the synthetic attribution baseline rather than appearing in
    // the agent's diff next to (or instead of) the imported upstream changes.
    std::fs::write(repo.join("base.txt"), "base\npre-existing dirt\n").unwrap();
    std::fs::write(repo.join("dirty-untracked.txt"), "pre-existing\n").unwrap();
    let pre = capture_pre_snapshot(&repo, &attempt)
        .unwrap()
        .expect("git repo detected");

    git_ok(&repo, &["merge", "-q", "--ff-only", "upstream"]);
    std::fs::write(repo.join("agent-owned.txt"), "only this file\n").unwrap();

    let captured = capture_post_diff(&pre, &attempt)
        .unwrap()
        .expect("own edit plus upstream metadata expected");
    let diff_path = captured.diff_path.as_ref().expect("changes.diff written");
    let diff_text = std::fs::read_to_string(diff_path).unwrap();
    assert!(diff_text.contains("agent-owned.txt"), "{diff_text}");
    assert!(diff_text.contains("only this file"), "{diff_text}");
    assert!(
        !diff_text.contains("upstream-only.txt"),
        "imported upstream file must not be attributed to the agent: {diff_text}"
    );
    assert!(
        !diff_text.contains("upstream-line"),
        "imported upstream edit must not be attributed to the agent: {diff_text}"
    );
    assert!(
        !diff_text.contains("pre-existing dirt"),
        "pre-existing dirty tracked edit must stay out of the agent diff: {diff_text}"
    );
    assert!(
        !diff_text.contains("dirty-untracked.txt"),
        "pre-existing untracked file must stay out of the agent diff: {diff_text}"
    );
    assert_eq!(captured.stat.files, 1);
    assert!(!captured.stat.includes_upstream);
    let upstream = upstream_json(&attempt);
    assert_eq!(upstream["imported"][0], upstream_oid);
    assert_eq!(upstream["own_commits"].as_array().unwrap().len(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_diff_own_merge_commit_records_upstream_and_own_commit_ids() {
    let (dir, repo, attempt, upstream_oid) = upstream_merge_fixture("crew-own-merge");
    let pre = capture_pre_snapshot(&repo, &attempt)
        .unwrap()
        .expect("git repo detected");

    git_ok(
        &repo,
        &["merge", "-q", "--no-ff", "-m", "merge upstream", "upstream"],
    );
    let merge_oid = git_stdout(&repo, &["rev-parse", "HEAD"]);

    let captured = capture_post_diff(&pre, &attempt)
        .unwrap()
        .expect("upstream metadata is captured for an own merge commit");
    let diff_path = captured
        .diff_path
        .as_ref()
        .expect("empty changes.diff written");
    assert_eq!(
        std::fs::read(diff_path).unwrap(),
        b"",
        "a clean merge commit imports upstream but adds no own content diff"
    );
    let upstream = upstream_json(&attempt);
    assert_eq!(upstream["imported"][0], upstream_oid);
    assert_eq!(upstream["own_commits"].as_array().unwrap().len(), 1);
    assert_eq!(upstream["own_commits"][0], merge_oid);
    assert!(!captured.stat.includes_upstream);

    let stat_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(attempt.join("diffstat.json")).unwrap()).unwrap();
    assert_eq!(stat_json["includes_upstream"], false);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_diff_upstream_attribution_conflict_omits_changes_diff() {
    let dir = temp_dir("crew-upstream-conflict");
    let repo = dir.join("repo");
    let attempt = dir.join("attempt");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&attempt).unwrap();
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "user.email", "test@example.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    std::fs::write(
        repo.join("conflict.txt"),
        "base
",
    )
    .unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    let base_head = git_stdout(&repo, &["rev-parse", "HEAD"]);

    git_ok(&repo, &["checkout", "-q", "-b", "upstream"]);
    std::fs::write(
        repo.join("conflict.txt"),
        "upstream
",
    )
    .unwrap();
    git_ok(&repo, &["commit", "-q", "-am", "upstream edit"]);
    let upstream_oid = git_stdout(&repo, &["rev-parse", "HEAD"]);
    git_ok(&repo, &["checkout", "-q", &base_head]);

    // The pre-turn tree has an uncommitted user edit in the same file. Moving
    // HEAD without touching the worktree then makes upstream reachable while
    // preserving that conflicting dirty state.
    std::fs::write(
        repo.join("conflict.txt"),
        "user dirt
",
    )
    .unwrap();
    let pre = capture_pre_snapshot(&repo, &attempt)
        .unwrap()
        .expect("git repo detected");
    git_ok(&repo, &["reset", "-q", "--soft", "upstream"]);

    let captured = capture_post_diff(&pre, &attempt)
        .unwrap()
        .expect("upstream metadata is captured when attribution fails");
    assert!(
        captured.diff_path.is_none(),
        "changes.diff must be omitted when the upstream attribution merge conflicts"
    );
    assert!(
        !attempt.join("changes.diff").exists(),
        "changes.diff must not be written on attribution failure"
    );
    assert!(captured.stat.includes_upstream);
    assert!(captured
        .upstream
        .as_ref()
        .is_some_and(|u| u.attribution_failed));
    let upstream = upstream_json(&attempt);
    assert_eq!(upstream["imported"][0], upstream_oid);
    let stat_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(attempt.join("diffstat.json")).unwrap()).unwrap();
    assert_eq!(stat_json["includes_upstream"], true);
    assert!(
        captured
            .upstream
            .as_ref()
            .unwrap()
            .chat_marker()
            .contains("changes.diff omitted"),
        "{}",
        captured.upstream.as_ref().unwrap().chat_marker()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_diff_own_commit_without_upstream_import_behaves_like_before() {
    let (dir, repo, attempt, _upstream_oid) = upstream_merge_fixture("crew-own-commit");
    let pre = capture_pre_snapshot(&repo, &attempt)
        .unwrap()
        .expect("git repo detected");

    std::fs::write(repo.join("base.txt"), "base\nagent-line\n").unwrap();
    git_ok(&repo, &["add", "base.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "agent work"]);

    let captured = capture_post_diff(&pre, &attempt)
        .unwrap()
        .expect("own commit content is still captured");
    let diff_path = captured.diff_path.as_ref().expect("changes.diff written");
    let diff_text = std::fs::read_to_string(diff_path).unwrap();
    assert!(diff_text.contains("agent-line"), "{diff_text}");
    assert!(captured.upstream.is_none());
    assert!(!captured.stat.includes_upstream);
    assert!(
        !attempt.join("upstream.json").exists(),
        "no upstream.json is written when nothing was imported"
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
            integration: None,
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

// --------------------------------------------------------------------------
// Crew worktrees (P1): trunk, member integration, wrong-branch recovery, land
// --------------------------------------------------------------------------

fn worktree_repo_fixture(tag: &str) -> (PathBuf, PathBuf) {
    let dir = temp_dir(tag);
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "user.email", "test@example.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    std::fs::write(repo.join(".gitignore"), ".omut/local/\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);
    (dir, repo)
}

#[test]
fn crew_trunk_absolutizes_relative_run_dir_before_git_worktree_add() {
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let cwd = std::env::current_dir().unwrap();
    let dir = cwd.join("target").join(format!(
        "zori-crew-test-relative-{}-{uniq}",
        std::process::id()
    ));
    let repo = dir.join("repo");
    let run_dir = dir.join("run-relative");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&run_dir).unwrap();
    git_ok(&repo, &["init", "-q"]);
    git_ok(&repo, &["config", "user.email", "test@example.com"]);
    git_ok(&repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "."]);
    git_ok(&repo, &["commit", "-q", "-m", "init"]);

    let rel_run_dir = run_dir.strip_prefix(&cwd).unwrap().to_path_buf();
    assert!(
        !rel_run_dir.is_absolute(),
        "fixture must be relative: {}",
        rel_run_dir.display()
    );

    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&rel_run_dir, &repo, "run-relative", None)
            .unwrap();
    let expected = run_dir.join("worktrees/.trunk");
    assert!(trunk.path.is_absolute());
    assert_eq!(
        std::fs::canonicalize(&trunk.path).unwrap(),
        std::fs::canonicalize(&expected).unwrap()
    );
    assert!(expected.join(".git").is_file());
    assert!(!repo.join("target").exists());

    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    let expected_member = run_dir.join("worktrees/alice");
    assert_eq!(
        std::fs::canonicalize(&checkout.path).unwrap(),
        std::fs::canonicalize(&expected_member).unwrap()
    );
    assert!(expected_member.join(".git").is_file());
    assert!(!repo.join("target").exists());
    assert!(crate::crew::workspace::remove_member_checkout(&rel_run_dir, &repo, "alice").unwrap());
    assert!(!expected_member.exists());
    assert!(!repo.join("target").exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_commit_integrate_and_squash_land() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-basic");
    let run_dir = dir.join("run-basic");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::create_dir_all(repo.join(".omut/local")).unwrap();
    std::fs::write(repo.join(".omut/local/instance.md"), "local\n").unwrap();

    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-basic", None).unwrap();
    assert!(run_dir.join("crew-trunk.json").is_file());
    let checkout = crate::crew::workspace::prepare_member(
        &mut trunk,
        &repo,
        "alice",
        &[".omut/local".to_string()],
        &[],
    )
    .unwrap();
    assert_eq!(checkout.cwd, checkout.path);
    assert!(checkout.path.join(".omut/local").is_symlink());
    assert_eq!(
        std::fs::read_to_string(checkout.path.join(".omut/local/instance.md")).unwrap(),
        "local\n"
    );

    std::fs::write(checkout.path.join("alice.txt"), "alice work\n").unwrap();
    let turn = crate::crew::workspace::turn_commit(&checkout, "run-basic", "inv-1").unwrap();
    assert!(turn.commit.is_some());
    let turn_commit = turn.commit.clone().unwrap();
    assert_eq!(
        git_stdout(&repo, &["show", "-s", "--format=%an", &turn_commit]),
        "zori/alice"
    );
    assert_eq!(
        git_stdout(&repo, &["show", "-s", "--format=%s", &turn_commit]),
        "crew(alice): turn [inv-1]"
    );
    let record =
        crate::crew::workspace::integrate_member(&mut trunk, &checkout, "inv-1", &[]).unwrap();
    assert_eq!(
        record.status,
        crate::crew::model::IntegrationStatus::Integrated
    );
    assert_eq!(
        std::fs::read_to_string(trunk.path.join("alice.txt")).unwrap(),
        "alice work\n"
    );
    assert!(
        !repo.join("alice.txt").exists(),
        "integration must not touch the original checkout before land"
    );
    let bob_view =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "bob", &[], &[]).unwrap();
    assert_eq!(
        bob_view.trunk_contributors,
        vec!["alice".to_string()],
        "the workspace context must know whose integrated work is visible"
    );

    let landed = crate::crew::workspace::land_trunk(
        &mut trunk,
        crate::config::CrewLandMode::Squash,
        Some("crew squash land"),
    )
    .unwrap();
    assert!(!landed.already_up_to_date);
    assert_eq!(
        std::fs::read_to_string(repo.join("alice.txt")).unwrap(),
        "alice work\n"
    );
    assert_eq!(
        git_stdout(&repo, &["rev-parse", "HEAD"]),
        landed.commit.clone().unwrap()
    );
    let message = git_stdout(&repo, &["log", "-1", "--format=%B", "HEAD"]);
    assert!(message.contains("Co-authored-by: zori/alice"), "{message}");

    // Squash landing intentionally resets the trunk onto the target commit.
    // The next prepare is therefore a non-FF sync of the member's historical
    // branch with the identical trunk tree; it must complete cleanly.
    let resynced =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    assert_eq!(
        git_stdout(&resynced.path, &["status", "--porcelain"]),
        "",
        "post-land non-FF sync must leave a clean member worktree"
    );
    let contains_trunk = Command::new("git")
        .current_dir(&resynced.path)
        .args([
            "merge-base",
            "--is-ancestor",
            &trunk.state.trunk_head,
            "HEAD",
        ])
        .output()
        .unwrap();
    assert!(contains_trunk.status.success());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_ensure_refuses_trunk_checkout_on_foreign_branch() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-trunk-branch");
    let run_dir = dir.join("run-trunk-branch");
    std::fs::create_dir_all(&run_dir).unwrap();
    let trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-trunk-branch", None)
            .unwrap();
    git_ok(&trunk.path, &["checkout", "-q", "-b", "operator-topic"]);

    let err = crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-trunk-branch", None)
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("refusing to mutate a non-zori branch"),
        "{err:#}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_link_ignored_shares_ignored_directory_without_tracking_it() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-link-ignored");
    std::fs::write(
        repo.join(".gitignore"),
        "shared-cache/\n/cache\\ dir\\*\\#/\n",
    )
    .unwrap();
    git_ok(&repo, &["add", ".gitignore"]);
    git_ok(&repo, &["commit", "-q", "-m", "ignore shared cache"]);
    std::fs::create_dir_all(repo.join("shared-cache")).unwrap();
    std::fs::write(repo.join("shared-cache/token.txt"), "shared\n").unwrap();
    std::fs::create_dir_all(repo.join("cache dir*#")).unwrap();
    std::fs::write(repo.join("cache dir*#/token.txt"), "special\n").unwrap();
    let run_dir = dir.join("run-link-ignored");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-link-ignored", None)
            .unwrap();

    let checkout = crate::crew::workspace::prepare_member(
        &mut trunk,
        &repo,
        "alice",
        &["shared-cache".to_string(), "cache dir*#".to_string()],
        &[],
    )
    .unwrap();
    let dest = checkout.path.join("shared-cache");
    assert!(
        std::fs::symlink_metadata(&dest)
            .unwrap()
            .file_type()
            .is_symlink(),
        "ignored directory must be shared as a symlink"
    );
    assert_eq!(
        std::fs::read_to_string(dest.join("token.txt")).unwrap(),
        "shared\n"
    );
    std::fs::write(dest.join("member.txt"), "through symlink\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("shared-cache/member.txt")).unwrap(),
        "through symlink\n"
    );
    let special = checkout.path.join("cache dir*#");
    assert!(
        std::fs::symlink_metadata(&special)
            .unwrap()
            .file_type()
            .is_symlink(),
        "special-character ignored directory must also be linked"
    );
    assert_eq!(
        std::fs::read_to_string(special.join("token.txt")).unwrap(),
        "special\n"
    );
    assert_eq!(
        git_stdout(&checkout.path, &["status", "--porcelain"]),
        "",
        "ignored shared files must not become member turn changes"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_wrong_branch_turn_is_squashed_back_to_member_branch() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-wrong-branch");
    let run_dir = dir.join("run-wrong");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-wrong", None).unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "bob", &[], &[]).unwrap();

    git_ok(&checkout.path, &["checkout", "-q", "-b", "evil"]);
    std::fs::write(checkout.path.join("rescued.txt"), "final tree\n").unwrap();
    let turn = crate::crew::workspace::turn_commit(&checkout, "run-wrong", "inv-2").unwrap();
    assert!(turn.commit.is_some());
    assert_eq!(
        git_stdout(&checkout.path, &["symbolic-ref", "--short", "HEAD"]),
        checkout.branch
    );
    assert_eq!(
        std::fs::read_to_string(checkout.path.join("rescued.txt")).unwrap(),
        "final tree\n"
    );
    assert_eq!(
        git_stdout(&checkout.path, &["status", "--porcelain"]),
        "",
        "wrong-branch recovery must leave the member checkout clean"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_worktree_members_integrate_distinct_files_without_touching_original() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-scheduler");
    let script = "printf \"$ZORI_NODE_ID content\\n\" > \"$ZORI_NODE_ID.txt\"; echo done";
    let mut flow = crew_flow(
        "worktree-crew",
        Some(repo.clone()),
        vec![
            crew_task("alice", "writer", Some("A"), false),
            crew_task("bob", "writer", Some("B"), false),
        ],
    );
    flow.harnesses.insert("writer".into(), sh_override(script));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });

    let run_dir = dir.join("run-worktree");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    let (_msg, _chain, invs) = coord
        .send_user_message(
            vec!["alice".into(), "bob".into()],
            "write".into(),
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

    let trunk_path = run_dir.join("worktrees/.trunk");
    assert_eq!(
        std::fs::read_to_string(trunk_path.join("alice.txt")).unwrap(),
        "alice content\n"
    );
    assert_eq!(
        std::fs::read_to_string(trunk_path.join("bob.txt")).unwrap(),
        "bob content\n"
    );
    assert!(
        !repo.join("alice.txt").exists() && !repo.join("bob.txt").exists(),
        "member integration must not edit the original checkout before land"
    );

    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert_eq!(crew.invocations.len(), 2);
        for inv in &crew.invocations {
            assert_eq!(
                inv.integration.as_ref().map(|r| r.status),
                Some(crate::crew::model::IntegrationStatus::Integrated),
                "invocation {inv:?}"
            );
            assert!(
                inv.workspace_note
                    .as_deref()
                    .is_some_and(|n| n.contains("mode: crew worktree")),
                "workspace note missing in {inv:?}"
            );
            let member_file = format!("{}.txt", inv.member);
            let other_file = if inv.member == "alice" {
                "bob.txt"
            } else {
                "alice.txt"
            };
            let diff_art = inv
                .artifacts
                .iter()
                .map(|id| &crew.artifacts[id])
                .find(|a| a.kind == "diff")
                .expect("each writer must produce a nonempty changes.diff");
            let diff = std::fs::read_to_string(run_dir.join(&diff_art.path)).unwrap();
            assert!(diff.contains(&member_file), "{diff}");
            assert!(
                !diff.contains(other_file),
                "colleague's trunk file must not be attributed to this member: {diff}"
            );
        }
        assert!(crew.invocations.iter().all(|i| i
            .integration
            .as_ref()
            .and_then(|r| r.to.as_ref())
            .is_some()));
    });
    assert_eq!(
        git_stdout(&run_dir.join("worktrees/alice"), &["status", "--porcelain"]),
        ""
    );
    assert_eq!(
        git_stdout(&run_dir.join("worktrees/bob"), &["status", "--porcelain"]),
        ""
    );
    assert_eq!(invs.len(), 2);
    for member in ["alice", "bob"] {
        let subject = git_stdout(
            &run_dir.join(format!("worktrees/{member}")),
            &["log", "-1", "--format=%an|%s"],
        );
        assert!(
            subject.starts_with(&format!("zori/{member}|crew({member}): done [")),
            "turn commit must use the ADR author/message shape, got: {subject}"
        );
    }

    // Exercise the same coordinator path used by `POST /crew/land` and the
    // `zori crew land` CLI: squash the integrated trunk onto the original
    // target branch without touching member worktrees.
    let landed = coord
        .land_crew_trunk(
            Some(crate::config::CrewLandMode::Squash),
            Some("test crew land".to_string()),
        )
        .await
        .unwrap();
    assert_eq!(landed["status"].as_str(), Some("landed"));
    assert!(landed["commit"].as_str().is_some_and(|c| !c.is_empty()));
    assert_eq!(
        std::fs::read_to_string(repo.join("alice.txt")).unwrap(),
        "alice content\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("bob.txt")).unwrap(),
        "bob content\n"
    );
    emitter.read(|st| {
        assert!(st.crew.as_ref().unwrap().messages.iter().any(|m| {
            m.kind == CrewMessageKind::System && m.body.contains("Crew trunk landed")
        }));
    });

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_worktree_conflicting_members_trigger_automatic_integration_fix() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-conflict");
    let barrier_dir = dir.join("barrier");
    std::fs::create_dir_all(&barrier_dir).unwrap();
    let started = barrier_dir.join("started");
    let fix_marker = barrier_dir.join("fix-attempted");
    let script = format!(
        "if git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then \
             if [ ! -f '{1}' ]; then \
                 touch '{1}'; \
                 printf \"<<<<<<< ours\\nconflict\\n>>>>>>> theirs\\n\" > conflict.txt; \
                 git add conflict.txt; \
             else \
                 printf \"resolved\\n\" > conflict.txt; \
                 git add conflict.txt; \
             fi; \
         else \
             echo \"$ZORI_NODE_ID\" >> '{0}'; \
             while [ $(sort -u '{0}' 2>/dev/null | wc -l) -lt 2 ]; do sleep 0.02; done; \
             printf \"$ZORI_NODE_ID\\n\" > conflict.txt; \
         fi; \
         echo done",
        started.display(),
        fix_marker.display()
    );
    let mut flow = crew_flow(
        "worktree-conflict-crew",
        Some(repo.clone()),
        vec![
            crew_task("alice", "writer", Some("A"), false),
            crew_task("bob", "writer", Some("B"), false),
        ],
    );
    flow.harnesses.insert("writer".into(), sh_override(&script));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        integration: Some(crate::config::CrewIntegrationConfig {
            union_paths: Vec::new(),
            fix_attempts: Some(2),
        }),
        ..Default::default()
    });

    let run_dir = dir.join("run-conflict");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    coord
        .send_user_message(
            vec!["alice".into(), "bob".into()],
            "write".into(),
            None,
            false,
        )
        .unwrap();

    wait_until(Duration::from_secs(10), || {
        emitter.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.invocations.len() == 4
                    && c.invocations
                        .iter()
                        .all(|i| i.status == InvocationStatus::Done)
            })
        })
    })
    .await;

    let (integrated, conflicts) = emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        (
            crew.invocations
                .iter()
                .filter(|i| {
                    i.integration.as_ref().map(|r| r.status)
                        == Some(crate::crew::model::IntegrationStatus::Integrated)
                })
                .count(),
            crew.invocations
                .iter()
                .filter(|i| {
                    i.integration.as_ref().map(|r| r.status)
                        == Some(crate::crew::model::IntegrationStatus::Conflict)
                })
                .count(),
        )
    });
    assert_eq!((integrated, conflicts), (2, 1));

    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert!(
            !crew.auto_paused,
            "successful automatic integration-fix must not pause autonomy"
        );
        assert!(
            crew.integration_blockers.is_empty(),
            "successful integration-fix must release the member blocker: {:?}",
            crew.integration_blockers
        );
        assert!(crew.messages.iter().any(|m| {
            m.kind == CrewMessageKind::System
                && m.body.contains("Automatic integration-fix task")
                && m.body.contains("conflict.txt")
        }));
        let conflict_inv = crew
            .invocations
            .iter()
            .find(|i| {
                i.integration.as_ref().map(|r| r.status)
                    == Some(crate::crew::model::IntegrationStatus::Conflict)
            })
            .unwrap();
        assert_eq!(
            conflict_inv.integration.as_ref().unwrap().conflict_files,
            vec!["conflict.txt".to_string()]
        );
        let result = crew
            .message(conflict_inv.result_message.as_ref().unwrap())
            .unwrap();
        assert_eq!(
            result.integration.as_ref().map(|r| r.status),
            Some(crate::crew::model::IntegrationStatus::Conflict)
        );
        let fixes = crew
            .invocations
            .iter()
            .filter(|i| i.trigger == InvocationTrigger::IntegrationFix)
            .collect::<Vec<_>>();
        assert_eq!(fixes.len(), 2, "marker-only resolution must earn one retry");
        assert!(fixes.iter().all(|f| f.member == conflict_inv.member));
        assert_eq!(
            fixes[0].parent_invocation.as_deref(),
            Some(conflict_inv.id.as_str())
        );
        assert_eq!(
            fixes[0].integration.as_ref().map(|r| r.status),
            Some(crate::crew::model::IntegrationStatus::Error),
            "textual conflict markers must fail the first fix turn commit: {:?}",
            fixes[0]
        );
        assert_eq!(
            fixes[1].parent_invocation.as_deref(),
            Some(fixes[0].id.as_str())
        );
        assert_eq!(
            fixes[1].integration.as_ref().map(|r| r.status),
            Some(crate::crew::model::IntegrationStatus::Integrated),
            "retry must integrate the resolved member branch: {:?}",
            fixes[1]
        );
        let chain = &crew.chains[&fixes[0].chain_id];
        assert_eq!(chain.autonomous_hops_used, 2);
    });

    let conflict_member = emitter.read(|st| {
        st.crew
            .as_ref()
            .unwrap()
            .invocations
            .iter()
            .find(|i| {
                i.integration.as_ref().map(|r| r.status)
                    == Some(crate::crew::model::IntegrationStatus::Conflict)
            })
            .map(|i| i.member.clone())
            .unwrap()
    });
    let conflict_tree = run_dir.join("worktrees").join(&conflict_member);
    assert_eq!(
        git_stdout(&conflict_tree, &["ls-files", "-u"]),
        "",
        "automatic fix must close the open member merge state"
    );
    assert_eq!(
        std::fs::read_to_string(run_dir.join("worktrees/.trunk/conflict.txt")).unwrap(),
        "resolved\n"
    );
    assert!(
        !repo.join("conflict.txt").exists(),
        "conflict integration must not touch the original checkout"
    );

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_worktree_integration_fix_exhaustion_pauses_for_operator() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-fix-exhausted");
    std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "conflict.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "conflict base"]);
    let barrier_dir = dir.join("barrier-exhausted");
    std::fs::create_dir_all(&barrier_dir).unwrap();
    let started = barrier_dir.join("started");
    let script = format!(
        "if ! git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then \
             echo \"$ZORI_NODE_ID\" >> '{0}'; \
             while [ $(sort -u '{0}' 2>/dev/null | wc -l) -lt 2 ]; do sleep 0.02; done; \
             printf \"$ZORI_NODE_ID\\n\" > conflict.txt; \
         fi; \
         echo done",
        started.display()
    );
    let mut flow = crew_flow(
        "worktree-fix-exhausted-crew",
        Some(repo.clone()),
        vec![
            crew_task("alice", "writer", Some("A"), false),
            crew_task("bob", "writer", Some("B"), false),
        ],
    );
    flow.harnesses.insert("writer".into(), sh_override(&script));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });

    let run_dir = dir.join("run-fix-exhausted");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    coord
        .send_user_message(
            vec!["alice".into(), "bob".into()],
            "write".into(),
            None,
            false,
        )
        .unwrap();

    wait_until(Duration::from_secs(10), || {
        emitter.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.invocations.len() == 3
                    && c.invocations
                        .iter()
                        .all(|i| i.status == InvocationStatus::Done)
            })
        })
    })
    .await;

    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        let fixes = crew
            .invocations
            .iter()
            .filter(|i| i.trigger == InvocationTrigger::IntegrationFix)
            .collect::<Vec<_>>();
        assert_eq!(fixes.len(), 1, "default fix_attempts=1 must not retry");
        assert_eq!(
            fixes[0].integration.as_ref().map(|r| r.status),
            Some(crate::crew::model::IntegrationStatus::Error)
        );
        let member = fixes[0].member.clone();
        let blocker = crew
            .integration_blockers
            .get(&member)
            .expect("failed fix must keep the member integration blocker");
        assert_eq!(blocker.fix_attempts, 1);
        assert_eq!(blocker.conflict_files, vec!["conflict.txt".to_string()]);
        assert!(
            crew.auto_paused,
            "exhausted automatic fix must pause autonomous communication"
        );
        assert!(crew.messages.iter().any(|m| {
            m.kind == CrewMessageKind::System
                && m.body
                    .contains("automatic integration-fix attempts are exhausted (1/1)")
                && m.body.contains("conflict.txt")
        }));
    });

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_integration_fix_retargets_open_ask_before_resume() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-ask-fix");
    std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "conflict.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "conflict base"]);
    let control = dir.join("control");
    std::fs::create_dir_all(&control).unwrap();
    let script = format!(
        "if git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then \
             printf \"resolved\\n\" > conflict.txt; \
             git add conflict.txt; \
         elif [ \"$ZORI_NODE_ID\" = alice ]; then \
             if [ ! -f '{0}/alice-first-done' ]; then \
                 touch '{0}/alice-started'; \
                 while [ ! -f '{0}/alice-release' ]; do sleep 0.02; done; \
                 printf \"alice\\n\" > alice.txt; \
                 touch '{0}/alice-first-done'; \
             else \
                 printf \"resumed\\n\" > alice-resume.txt; \
             fi; \
         elif [ \"$ZORI_NODE_ID\" = bob ]; then \
             printf \"bob\\n\" > conflict.txt; \
             touch '{0}/bob-started'; \
             while [ ! -f '{0}/bob-release' ]; do sleep 0.02; done; \
         else \
             while [ ! -f '{0}/bob-started' ]; do sleep 0.02; done; \
             printf \"carol\\n\" > conflict.txt; \
         fi; \
         echo done",
        control.display()
    );
    let mut flow = crew_flow(
        "worktree-ask-fix-crew",
        Some(repo.clone()),
        vec![
            crew_task("alice", "writer", Some("A"), false),
            crew_task("bob", "writer", Some("B"), false),
            crew_task("carol", "writer", Some("C"), false),
        ],
    );
    flow.harnesses.insert("writer".into(), sh_override(&script));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });

    let run_dir = dir.join("run-ask-fix");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    let (_msg, _chain, invs) = coord
        .send_user_message(
            vec!["alice".into(), "carol".into()],
            "work".into(),
            None,
            false,
        )
        .unwrap();
    let alice_inv = invs[0].id.clone();
    let carol_inv = invs[1].id.clone();

    wait_until(Duration::from_secs(5), || {
        control.join("alice-started").is_file()
    })
    .await;
    let alice_claims = AgentClaims {
        run_id: emitter.persistence_snapshot().run_id,
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(alice_inv.clone()),
    };
    let ask = coord
        .agent_say(
            &alice_claims,
            vec!["bob".into()],
            CrewMessageKind::Ask,
            "please implement the conflicting piece".into(),
            vec![],
        )
        .unwrap();
    let ask_id = ask.ask_waits[0].id.clone();
    std::fs::write(control.join("alice-release"), "go").unwrap();

    wait_until(Duration::from_secs(8), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&carol_inv))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    assert!(
        control.join("bob-started").is_file(),
        "carol must not finish before bob has prepared and written his side"
    );
    std::fs::write(control.join("bob-release"), "go").unwrap();

    wait_until(Duration::from_secs(12), || {
        emitter.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.invocations.len() == 5
                    && c.invocations
                        .iter()
                        .all(|i| i.status == InvocationStatus::Done)
            })
        })
    })
    .await;

    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        let wait = &crew.ask_waits[&ask_id];
        assert_eq!(wait.status, AskWaitStatus::Answered);
        let fix = crew
            .invocations
            .iter()
            .find(|i| i.trigger == InvocationTrigger::IntegrationFix)
            .expect("bob conflict must enqueue an integration-fix");
        assert_eq!(fix.member, "bob");
        assert_eq!(fix.fulfills_ask_id.as_deref(), Some(ask_id.as_str()));
        assert_eq!(wait.target_invocation, fix.id);
        assert_eq!(
            wait.reply_message_id,
            fix.result_message.clone(),
            "the successful fix invocation, not the conflicted turn, must answer the ask"
        );
        assert_eq!(
            fix.integration.as_ref().map(|r| r.status),
            Some(crate::crew::model::IntegrationStatus::Integrated)
        );
        assert!(crew.integration_blockers.is_empty());
        assert!(!crew.auto_paused);
        assert!(crew
            .invocations
            .iter()
            .any(|i| i.trigger == InvocationTrigger::AskResume && i.member == "alice"));
        let chain = &crew.chains[&fix.chain_id];
        assert_eq!(chain.autonomous_hops_used, 3);
    });
    assert_eq!(
        std::fs::read_to_string(run_dir.join("worktrees/.trunk/conflict.txt")).unwrap(),
        "resolved\n"
    );

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_operator_recovery_user_turn_adopts_orphaned_integration_ask() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-operator-ask-recovery");
    std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "conflict.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "conflict base"]);
    let control = dir.join("control-operator-recovery");
    std::fs::create_dir_all(&control).unwrap();
    let script = format!(
        "if git rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then \
             : deliberately leave the automatic fix unresolved; \
         elif [ \"$ZORI_NODE_ID\" = alice ]; then \
             if [ ! -f '{0}/alice-first-done' ]; then \
                 touch '{0}/alice-started'; \
                 while [ ! -f '{0}/alice-release' ]; do sleep 0.02; done; \
                 printf \"alice\\n\" > alice.txt; \
                 touch '{0}/alice-first-done'; \
             else \
                 printf \"resumed\\n\" > alice-resume.txt; \
             fi; \
         elif [ \"$ZORI_NODE_ID\" = bob ]; then \
             if [ ! -f '{0}/bob-initial-done' ]; then \
                 printf \"bob\\n\" > conflict.txt; \
                 touch '{0}/bob-started'; \
                 while [ ! -f '{0}/bob-release' ]; do sleep 0.02; done; \
                 touch '{0}/bob-initial-done'; \
             else \
                 printf \"operator recovery\\n\" > bob-recovery.txt; \
             fi; \
         else \
             while [ ! -f '{0}/bob-started' ]; do sleep 0.02; done; \
             printf \"carol\\n\" > conflict.txt; \
         fi; \
         echo done",
        control.display()
    );
    let mut flow = crew_flow(
        "operator-ask-recovery-crew",
        Some(repo.clone()),
        vec![
            crew_task("alice", "writer", Some("A"), false),
            crew_task("bob", "writer", Some("B"), false),
            crew_task("carol", "writer", Some("C"), false),
        ],
    );
    flow.harnesses.insert("writer".into(), sh_override(&script));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });

    let run_dir = dir.join("run-operator-ask-recovery");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    let (_msg, _chain, invs) = coord
        .send_user_message(
            vec!["alice".into(), "carol".into()],
            "work".into(),
            None,
            false,
        )
        .unwrap();
    let alice_inv = invs[0].id.clone();
    let carol_inv = invs[1].id.clone();

    wait_until(Duration::from_secs(5), || {
        control.join("alice-started").is_file()
    })
    .await;
    let alice_claims = AgentClaims {
        run_id: emitter.persistence_snapshot().run_id,
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(alice_inv.clone()),
    };
    let ask = coord
        .agent_say(
            &alice_claims,
            vec!["bob".into()],
            CrewMessageKind::Ask,
            "please implement the conflicting piece".into(),
            vec![],
        )
        .unwrap();
    let ask_id = ask.ask_waits[0].id.clone();
    std::fs::write(control.join("alice-release"), "go").unwrap();

    wait_until(Duration::from_secs(8), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&carol_inv))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    std::fs::write(control.join("bob-release"), "go").unwrap();

    wait_until(Duration::from_secs(8), || {
        emitter.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.auto_paused
                    && c.invocations.iter().any(|i| {
                        i.trigger == InvocationTrigger::IntegrationFix
                            && i.status == InvocationStatus::Done
                    })
            })
        })
    })
    .await;

    let bob_tree = run_dir.join("worktrees").join("bob");
    std::fs::write(bob_tree.join("conflict.txt"), "resolved\n").unwrap();
    git_ok(&bob_tree, &["add", "conflict.txt"]);
    let (_recovery_msg, _recovery_chain, recovery_invs) = coord
        .send_user_message(
            vec!["bob".into()],
            "continue after manual resolution".into(),
            None,
            false,
        )
        .unwrap();
    let recovery_inv = recovery_invs[0].id.clone();
    wait_until(Duration::from_secs(8), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&recovery_inv))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        let wait = &crew.ask_waits[&ask_id];
        assert_eq!(wait.status, AskWaitStatus::Answered);
        assert_eq!(
            wait.target_invocation, recovery_inv,
            "successful operator-recovery integration must adopt the orphaned ask"
        );
        assert!(crew.integration_blockers.is_empty());
    });

    coord.set_paused(false).unwrap();
    wait_until(Duration::from_secs(8), || {
        emitter.read(|st| {
            st.crew.as_ref().is_some_and(|c| {
                c.invocations.iter().any(|i| {
                    i.trigger == InvocationTrigger::AskResume && i.status == InvocationStatus::Done
                })
            })
        })
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(run_dir.join("worktrees/.trunk/alice-resume.txt")).unwrap(),
        "resumed
"
    );

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_sync_upstream_merges_advanced_target_before_land() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-upstream-sync");
    let run_dir = dir.join("run-upstream-sync");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-upstream-sync", None)
            .unwrap();
    let base_before = trunk.state.base_commit.clone();

    std::fs::write(repo.join("upstream.txt"), "upstream\n").unwrap();
    git_ok(&repo, &["add", "upstream.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "upstream work"]);
    let upstream_head = git_stdout(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(upstream_head, base_before);

    let outcome = crate::crew::workspace::sync_upstream(&mut trunk, &[]).unwrap();
    assert_eq!(
        outcome,
        crate::crew::workspace::UpstreamSyncOutcome::Merged {
            target_head: upstream_head.clone(),
            from: base_before.clone(),
            to: trunk.state.trunk_head.clone(),
        }
    );
    assert_eq!(trunk.state.base_commit, upstream_head);
    assert!(trunk.state.upstream_synced_at.is_some());
    assert_eq!(
        std::fs::read_to_string(trunk.path.join("upstream.txt")).unwrap(),
        "upstream\n"
    );

    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    assert!(checkout.path.join("upstream.txt").is_file());
    std::fs::write(checkout.path.join("crew.txt"), "crew\n").unwrap();
    crate::crew::workspace::turn_commit(&checkout, "run-upstream-sync", "inv-1").unwrap();
    crate::crew::workspace::integrate_member(&mut trunk, &checkout, "inv-1", &[]).unwrap();
    let landed = crate::crew::workspace::land_trunk(
        &mut trunk,
        crate::config::CrewLandMode::Squash,
        Some("crew plus upstream"),
    )
    .unwrap();
    assert!(landed.commit.is_some());
    assert_eq!(
        std::fs::read_to_string(repo.join("crew.txt")).unwrap(),
        "crew\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("upstream.txt")).unwrap(),
        "upstream\n"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_sync_upstream_conflict_aborts_and_keeps_old_trunk() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-upstream-conflict");
    std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "conflict.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "conflict base"]);
    let run_dir = dir.join("run-upstream-conflict");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-upstream-conflict", None)
            .unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    std::fs::write(checkout.path.join("conflict.txt"), "crew\n").unwrap();
    crate::crew::workspace::turn_commit(&checkout, "run-upstream-conflict", "inv-1").unwrap();
    crate::crew::workspace::integrate_member(&mut trunk, &checkout, "inv-1", &[]).unwrap();
    let trunk_before = trunk.state.trunk_head.clone();
    let base_before = trunk.state.base_commit.clone();

    std::fs::write(repo.join("conflict.txt"), "upstream\n").unwrap();
    git_ok(&repo, &["add", "conflict.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "upstream conflicting work"]);
    let upstream_head = git_stdout(&repo, &["rev-parse", "HEAD"]);

    let outcome = crate::crew::workspace::sync_upstream(&mut trunk, &[]).unwrap();
    assert_eq!(
        outcome,
        crate::crew::workspace::UpstreamSyncOutcome::Conflict {
            target_head: upstream_head,
            conflict_files: vec!["conflict.txt".to_string()],
        }
    );
    assert_eq!(trunk.state.trunk_head, trunk_before);
    assert_eq!(trunk.state.base_commit, base_before);
    assert_eq!(git_stdout(&trunk.path, &["ls-files", "-u"]), "");
    assert_eq!(
        std::fs::read_to_string(trunk.path.join("conflict.txt")).unwrap(),
        "crew\n"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_user_chain_syncs_advanced_upstream_before_first_member_turn() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-upstream-hook");
    let run_dir = dir.join("run-upstream-hook");
    std::fs::create_dir_all(&run_dir).unwrap();
    crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-upstream-hook", None).unwrap();

    std::fs::write(repo.join("upstream.txt"), "upstream\n").unwrap();
    git_ok(&repo, &["add", "upstream.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "upstream before chain"]);

    let script = "cp upstream.txt upstream-seen.txt 2>/dev/null || printf missing > upstream-seen.txt; echo done";
    let mut flow = crew_flow(
        "upstream-hook-crew",
        Some(repo.clone()),
        vec![crew_task("alice", "writer", Some("A"), false)],
    );
    flow.harnesses.insert("writer".into(), sh_override(script));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    let (_, _, invs) = coord
        .send_user_message(vec!["alice".into()], "write".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(8), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    assert_eq!(
        std::fs::read_to_string(run_dir.join("worktrees/.trunk/upstream-seen.txt")).unwrap(),
        "upstream\n"
    );
    let state: crate::crew::workspace::CrewTrunkState =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join("crew-trunk.json")).unwrap())
            .unwrap();
    assert!(state.upstream_synced_at.is_some());

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_participant_land_commits_checkpoint_and_enforces_membership() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-participant-land");
    let mut flow = crew_flow(
        "participant-land-crew",
        Some(repo.clone()),
        vec![crew_task("alice", "echo", Some("A"), false)],
    );
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        land: Some(crate::config::CrewLandConfig {
            target: None,
            mode: None,
            members: vec!["alice".to_string()],
        }),
        ..Default::default()
    });
    let run_dir = dir.join("run-participant-land");
    let (emitter, _tracked, coord) = build_crew_runtime(flow, &run_dir);
    let (_msg, _chain, invs) = coord
        .send_user_message(vec!["alice".into()], "work".into(), None, false)
        .unwrap();
    let inv_id = invs[0].id.clone();
    emitter.mutate_control(|st| {
        st.nodes.get_mut("alice").unwrap().status = TaskStatus::Running;
        let crew = st.crew.as_mut().unwrap();
        crew.queues.get_mut("alice").unwrap().clear();
        crew.invocation_mut(&inv_id).unwrap().status = InvocationStatus::Running;
    });

    let run_id = run_dir.file_name().unwrap().to_string_lossy().into_owned();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, &run_id, None).unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    std::fs::write(checkout.path.join("checkpoint.txt"), "checkpoint\n").unwrap();

    let run_id_for_claims = emitter.persistence_snapshot().run_id;
    let unauthorized_scope = AgentClaims {
        run_id: run_id_for_claims.clone(),
        node_id: "alice".into(),
        scopes: AgentScope::crew(),
        depth: 0,
        invocation_id: Some(inv_id.clone()),
    };
    let err = coord
        .agent_land_crew_trunk(&unauthorized_scope, None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "missing_land_scope");

    let mut scopes = AgentScope::crew();
    scopes.push(AgentScope::CrewLand);
    let unauthorized_member = AgentClaims {
        run_id: run_id_for_claims.clone(),
        node_id: "bob".into(),
        scopes: scopes.clone(),
        depth: 0,
        invocation_id: Some(inv_id.clone()),
    };
    let err = coord
        .agent_land_crew_trunk(&unauthorized_member, None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "land_not_allowed");

    let claims = AgentClaims {
        run_id: run_id_for_claims,
        node_id: "alice".into(),
        scopes,
        depth: 0,
        invocation_id: Some(inv_id.clone()),
    };
    let landed = coord
        .agent_land_crew_trunk(&claims, None, Some("participant checkpoint land".into()))
        .await
        .unwrap();
    assert_eq!(landed["status"].as_str(), Some("landed"));
    let checkpoint = landed["checkpoint_commit"].as_str().unwrap();
    assert!(!checkpoint.is_empty());
    assert_eq!(
        git_stdout(&repo, &["show", "-s", "--format=%an", checkpoint]),
        "zori/alice"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("checkpoint.txt")).unwrap(),
        "checkpoint\n"
    );
    let land_message = git_stdout(&repo, &["log", "-1", "--format=%B", "HEAD"]);
    assert!(
        land_message.contains("Co-authored-by: zori/alice"),
        "{land_message}"
    );
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert!(crew.messages.iter().any(|m| {
            m.kind == CrewMessageKind::System && m.body.contains("checkpoint requested by @alice")
        }));
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_discard_archives_resets_and_unblocks_land() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-discard");
    let run_dir = dir.join("run-discard");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-discard", None).unwrap();
    let alice =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    let bob = crate::crew::workspace::prepare_member(&mut trunk, &repo, "bob", &[], &[]).unwrap();

    std::fs::write(alice.path.join("conflict.txt"), "alice\n").unwrap();
    std::fs::write(bob.path.join("conflict.txt"), "bob\n").unwrap();
    crate::crew::workspace::turn_commit(&alice, "run-discard", "inv-a").unwrap();
    crate::crew::workspace::turn_commit(&bob, "run-discard", "inv-b").unwrap();
    let first = crate::crew::workspace::integrate_member(&mut trunk, &alice, "inv-a", &[]).unwrap();
    assert_eq!(
        first.status,
        crate::crew::model::IntegrationStatus::Integrated
    );
    let conflict =
        crate::crew::workspace::integrate_member(&mut trunk, &bob, "inv-b", &[]).unwrap();
    assert_eq!(
        conflict.status,
        crate::crew::model::IntegrationStatus::Conflict
    );
    assert!(run_dir.join("worktrees/bob/.git").exists());
    assert!(crate::crew::workspace::land_trunk(
        &mut trunk,
        crate::config::CrewLandMode::Squash,
        None
    )
    .unwrap_err()
    .to_string()
    .contains("unresolved crew integration conflict"));

    let divergence_before = trunk.member_divergence("bob").unwrap().unwrap();
    assert!(
        divergence_before.0 > 0,
        "conflicted bob branch must be ahead of trunk: {divergence_before:?}"
    );
    let (discarded, archive) = crate::crew::workspace::discard_member_integration(
        &mut trunk,
        &bob,
        "operator-discard-test",
        conflict.conflict_files.clone(),
    )
    .unwrap();
    assert_eq!(
        discarded.status,
        crate::crew::model::IntegrationStatus::Discarded
    );
    assert_eq!(
        git_stdout(&repo, &["show", &format!("{archive}:conflict.txt")]),
        "bob"
    );
    assert_eq!(
        std::fs::read_to_string(bob.path.join("conflict.txt")).unwrap(),
        "alice\n"
    );
    assert_eq!(trunk.member_divergence("bob").unwrap(), Some((0, 0)));

    let landed = crate::crew::workspace::land_trunk(
        &mut trunk,
        crate::config::CrewLandMode::Squash,
        Some("land after discard"),
    )
    .unwrap();
    assert!(!landed.already_up_to_date);
    assert_eq!(
        std::fs::read_to_string(repo.join("conflict.txt")).unwrap(),
        "alice\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_operator_forced_retry_runs_fix_without_unpausing_autonomy() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-retry");
    let mut flow = crew_flow(
        "retry-conflict-crew",
        Some(repo.clone()),
        vec![crew_task("alice", "echo", Some("A"), false)],
    );
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        integration: Some(crate::config::CrewIntegrationConfig {
            union_paths: Vec::new(),
            fix_attempts: Some(1),
        }),
        ..Default::default()
    });
    let run_dir = dir.join("run-retry");
    let (emitter, _tracked, coord) = build_crew_runtime(flow, &run_dir);
    let (_msg, _chain, invs) = coord
        .send_user_message(vec!["alice".into()], "write".into(), None, false)
        .unwrap();
    let parent_id = invs[0].id.clone();
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        let parent = crew.invocation_mut(&parent_id).unwrap();
        parent.status = InvocationStatus::Done;
        parent.integration = Some(crate::crew::model::IntegrationRecord {
            status: crate::crew::model::IntegrationStatus::Conflict,
            from: None,
            to: None,
            conflict_files: vec!["conflict.txt".into()],
            error: None,
        });
        crew.auto_paused = true;
        crew.integration_blockers.insert(
            "alice".into(),
            IntegrationBlocker {
                since_invocation: parent_id.clone(),
                status: crate::crew::model::IntegrationStatus::Conflict,
                conflict_files: vec!["conflict.txt".into()],
                error: None,
                fix_attempts: 1,
                pending_ask_id: None,
                updated_at: 1,
            },
        );
    });

    let retried = coord.retry_integration_fix("alice").unwrap();
    assert_eq!(retried["status"].as_str(), Some("queued"));
    let fix_id = retried["invocation"]["id"].as_str().unwrap().to_string();
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        let fix = crew.invocation(&fix_id).unwrap();
        assert_eq!(fix.trigger, InvocationTrigger::IntegrationFix);
        assert!(fix.operator_forced);
        assert!(!fix.paused_by_gate);
        assert_eq!(
            crew.queues.get("alice").unwrap().first(),
            Some(&fix_id),
            "operator retry must jump ahead of the ordinary user turn"
        );
        assert!(
            crew.auto_paused,
            "operator-forced retry must not resume unrelated autonomous traffic"
        );
        assert_eq!(crew.integration_blockers["alice"].fix_attempts, 1);
    });

    let err = coord.retry_integration_fix("alice").unwrap_err();
    assert_eq!(err.code(), "integration_fix_in_flight");

    // Once that fix is running, discard must fail before touching git or the
    // queue. Exercise both the cheap production precheck and the atomic helper
    // used for the recheck inside the control-state mutation.
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.invocation_mut(&fix_id).unwrap().status = InvocationStatus::Running;
    });
    let err = coord
        .cancel_queued_integration_fixes_for_discard("alice")
        .unwrap_err();
    assert_eq!(err.code(), "integration_fix_running");
    let err = coord.discard_integration("alice").await.unwrap_err();
    assert_eq!(err.code(), "integration_fix_running");
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert_eq!(
            crew.invocation(&fix_id).unwrap().status,
            InvocationStatus::Running
        );
        assert_eq!(crew.queues.get("alice").unwrap().first(), Some(&fix_id));
        assert!(crew.integration_blockers.contains_key("alice"));
    });

    // When no fix is active, the same atomic transition cancels exactly the
    // queued fix before any git mutation can begin.
    emitter.mutate_control(|st| {
        let crew = st.crew.as_mut().unwrap();
        crew.invocation_mut(&fix_id).unwrap().status = InvocationStatus::Queued;
    });
    coord
        .cancel_queued_integration_fixes_for_discard("alice")
        .unwrap();
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        let fix = crew.invocation(&fix_id).unwrap();
        assert_eq!(fix.status, InvocationStatus::Cancelled);
        assert!(
            fix.error
                .as_deref()
                .is_some_and(|error| error.contains("operator started discarding")),
            "{fix:?}"
        );
        assert!(crew.integration_blockers.contains_key("alice"));
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_workspace_migration_switches_idle_team_and_resets_sessions() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-migration");
    let flow = crew_flow(
        "migration-crew",
        Some(repo.clone()),
        vec![crew_task("alice", "echo", Some("A"), false)],
    );
    let run_dir = dir.join("run-migration");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    emitter.mutate_control(|st| {
        st.nodes.get_mut("alice").unwrap().session = Some(SessionRef::Echo);
    });
    std::fs::write(repo.join("dirty.txt"), "not committed\n").unwrap();

    let status = coord.crew_workspace_status().await.unwrap();
    assert_eq!(status["workspace"].as_str(), Some("shared"));
    assert_eq!(status["idle"].as_bool(), Some(true));
    assert_eq!(status["git_repo"].as_bool(), Some(true));
    assert_eq!(status["checkout_dirty"].as_array().unwrap().len(), 1);

    let migrated = coord
        .set_crew_workspace(crate::config::CrewWorkspaceMode::Worktree, false)
        .await
        .unwrap();
    assert_eq!(migrated["changed"].as_bool(), Some(true));
    assert_eq!(migrated["fresh_sessions"].as_u64(), Some(1));
    assert!(
        migrated["warning"]
            .as_str()
            .unwrap()
            .contains("uncommitted"),
        "{migrated}"
    );
    assert!(run_dir.join("worktrees/.trunk").is_dir());
    let persisted = std::fs::read_to_string(run_dir.join("flow.yml")).unwrap();
    assert!(
        persisted.contains("workspace: worktree"),
        "migration must persist flow.yml before live state changes: {persisted}"
    );
    emitter.read(|st| {
        assert_eq!(
            st.crew.as_ref().unwrap().config.workspace,
            crate::config::CrewWorkspaceMode::Worktree
        );
        assert!(st.nodes["alice"].session.is_none());
        assert!(st.crew.as_ref().unwrap().messages.iter().any(|m| {
            m.kind == CrewMessageKind::System && m.body.contains("switched to worktree")
        }));
    });
    assert_eq!(
        tracked.effective_flow().crew.unwrap().workspace,
        Some(crate::config::CrewWorkspaceMode::Worktree)
    );

    // Simulate integrated-but-unlanded trunk content, then require explicit abandonment.
    let trunk_path = run_dir.join("worktrees/.trunk");
    std::fs::write(trunk_path.join("trunk-only.txt"), "trunk\n").unwrap();
    git_ok(&trunk_path, &["add", "trunk-only.txt"]);
    git_ok(&trunk_path, &["commit", "-q", "-m", "integrated"]);
    let err = coord
        .set_crew_workspace(crate::config::CrewWorkspaceMode::Shared, false)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unlanded_trunk");
    let back = coord
        .set_crew_workspace(crate::config::CrewWorkspaceMode::Shared, true)
        .await
        .unwrap();
    assert_eq!(back["workspace"].as_str(), Some("shared"));
    assert_eq!(back["unlanded_files"].as_u64(), Some(1));
    assert!(
        back["warning"].as_str().unwrap().contains("unlanded"),
        "{back}"
    );
    emitter.read(|st| {
        assert_eq!(
            st.crew.as_ref().unwrap().config.workspace,
            crate::config::CrewWorkspaceMode::Shared
        );
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_mode_recovers_from_persisted_flow_and_clears_sessions() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-recover-mode");
    let mut flow = crew_flow(
        "recover-mode-crew",
        Some(repo),
        vec![crew_task("alice", "echo", Some("A"), false)],
    );
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });
    let run_dir = dir.join("run-recover-mode");
    let (emitter, _tracked, _coord) = build_crew_runtime(flow.clone(), &run_dir);
    emitter.mutate_control(|st| {
        st.nodes.get_mut("alice").unwrap().session = Some(SessionRef::Echo);
        // Simulate the crash window after flow.yml was written but before the
        // live Crew state mutation was persisted: durable flow is worktree,
        // while the old state snapshot still says shared.
        st.crew.as_mut().unwrap().config.workspace = crate::config::CrewWorkspaceMode::Shared;
    });
    let mut snap = emitter.read(|st| st.clone());
    assert!(recover_crew_on_load(&mut snap, &flow, 42));
    assert_eq!(
        snap.crew.as_ref().unwrap().config.workspace,
        crate::config::CrewWorkspaceMode::Worktree
    );
    assert!(snap.nodes["alice"].session.is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_workspace_migration_guards_busy_team_and_non_git_cwd() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-migration-guards");
    let flow = crew_flow(
        "migration-busy-crew",
        Some(repo.clone()),
        vec![crew_task("alice", "echo", Some("A"), false)],
    );
    let run_dir = dir.join("run-migration-busy");
    let (_emitter, _tracked, coord) = build_crew_runtime(flow, &run_dir);
    let (_msg, _chain, invs) = coord
        .send_user_message(
            vec!["alice".into()],
            "keep the crew busy".into(),
            None,
            false,
        )
        .unwrap();
    assert_eq!(invs.len(), 1);
    let err = coord
        .set_crew_workspace(crate::config::CrewWorkspaceMode::Worktree, false)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "crew_not_idle");

    let plain = dir.join("plain-cwd");
    std::fs::create_dir_all(&plain).unwrap();
    let plain_flow = crew_flow(
        "migration-non-git-crew",
        Some(plain),
        vec![crew_task("alice", "echo", Some("A"), false)],
    );
    let plain_run_dir = dir.join("run-migration-non-git");
    let (_emitter, _tracked, coord) = build_crew_runtime(plain_flow, &plain_run_dir);
    let err = coord
        .set_crew_workspace(crate::config::CrewWorkspaceMode::Worktree, false)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "not_a_git_repo");
    assert!(
        err.message().contains("requires the flow cwd"),
        "non-git failure should explain the precondition: {}",
        err.message()
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_worktree_config_validation_rejects_unsafe_or_conflicting_shapes() {
    let mut flow = crew_flow(
        "bad-worktree",
        None,
        vec![crew_task("alice", "echo", Some("A"), false)],
    );
    flow.tasks[0].cwd = Some(PathBuf::from("/tmp/x"));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        integration: Some(crate::config::CrewIntegrationConfig {
            union_paths: vec!["../escape".to_string()],
            fix_attempts: Some(0),
        }),
        land: Some(crate::config::CrewLandConfig {
            target: Some("bad branch".to_string()),
            mode: None,
            members: vec!["missing".to_string()],
        }),
        link_ignored: vec!["".to_string()],
        ..Default::default()
    });
    let errors = crate::config::validate_crew_flow(&flow);
    assert!(errors.iter().any(|e| e.contains("../escape")), "{errors:?}");
    assert!(
        errors.iter().any(|e| e.contains("fix_attempts")),
        "{errors:?}"
    );
    assert!(
        errors.iter().any(|e| e.contains("land.target")),
        "{errors:?}"
    );
    assert!(errors.iter().any(|e| e.contains("missing")), "{errors:?}");

    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });
    flow.tasks[0].cwd = Some(PathBuf::from("/tmp/x"));
    flow.tasks[0].workspace = Some(crate::config::Workspace::Task);
    let errors = crate::config::validate_crew_flow(&flow);
    assert!(
        !errors
            .iter()
            .any(|e| e.contains("cwd") || e.contains("workspace")),
        "explicit cwd/task members are valid non-integrated escape hatches: {errors:?}"
    );

    flow.tasks[0].cwd = None;
    flow.tasks[0].workspace = Some(crate::config::Workspace::Flow);
    let errors = crate::config::validate_crew_flow(&flow);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("cannot force workspace flow")),
        "{errors:?}"
    );

    flow.tasks[0].workspace = None;
    flow.tasks[0].id = "crew".to_string();
    let errors = crate::config::validate_crew_flow(&flow);
    assert!(
        errors
            .iter()
            .any(|e| e.contains("collides with the zori-managed trunk branch")),
        "{errors:?}"
    );
}

#[test]
fn crew_workspace_union_paths_merge_parallel_log_edits_without_conflict() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-union");
    std::fs::create_dir_all(repo.join(".omut")).unwrap();
    std::fs::write(repo.join(".omut/log.md"), "- base entry\n").unwrap();
    git_ok(&repo, &["add", ".omut/log.md"]);
    git_ok(&repo, &["commit", "-q", "-m", "log base"]);
    let run_dir = dir.join("run-union");
    std::fs::create_dir_all(&run_dir).unwrap();
    let union = vec![".omut/log.md".to_string()];

    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-union", None).unwrap();
    let alice =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &union).unwrap();
    let bob =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "bob", &[], &union).unwrap();
    std::fs::write(
        alice.path.join(".omut/log.md"),
        "- alice entry\n- base entry\n",
    )
    .unwrap();
    crate::crew::workspace::turn_commit(&alice, "run-union", "inv-a").unwrap();
    std::fs::write(bob.path.join(".omut/log.md"), "- bob entry\n- base entry\n").unwrap();
    crate::crew::workspace::turn_commit(&bob, "run-union", "inv-b").unwrap();

    let ra = crate::crew::workspace::integrate_member(&mut trunk, &alice, "inv-a", &union).unwrap();
    let rb = crate::crew::workspace::integrate_member(&mut trunk, &bob, "inv-b", &union).unwrap();
    assert_eq!(ra.status, crate::crew::model::IntegrationStatus::Integrated);
    assert_eq!(
        rb.status,
        crate::crew::model::IntegrationStatus::Integrated,
        "union path must avoid the overlapping top-insert conflict: {rb:?}"
    );
    let merged = std::fs::read_to_string(trunk.path.join(".omut/log.md")).unwrap();
    assert!(merged.contains("alice entry"), "{merged}");
    assert!(merged.contains("bob entry"), "{merged}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_land_refuses_dirty_overlapping_original_checkout() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-dirty-land");
    let run_dir = dir.join("run-dirty-land");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-dirty", None).unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    std::fs::write(checkout.path.join("alice.txt"), "crew version\n").unwrap();
    crate::crew::workspace::turn_commit(&checkout, "run-dirty", "inv-1").unwrap();
    crate::crew::workspace::integrate_member(&mut trunk, &checkout, "inv-1", &[]).unwrap();
    let target_before = git_stdout(&repo, &["rev-parse", "HEAD"]);

    // The same path exists as an untracked operator file in the original
    // checkout. Git itself must veto the FF update rather than overwriting it.
    std::fs::write(repo.join("alice.txt"), "operator local\n").unwrap();
    let err =
        crate::crew::workspace::land_trunk(&mut trunk, crate::config::CrewLandMode::Squash, None)
            .unwrap_err();
    assert!(
        format!("{err:#}").contains("updating checked-out target branch failed"),
        "{err:#}"
    );
    assert_eq!(git_stdout(&repo, &["rev-parse", "HEAD"]), target_before);
    assert_eq!(
        std::fs::read_to_string(repo.join("alice.txt")).unwrap(),
        "operator local\n"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_ensure_aborts_unfinished_trunk_merge_after_crash() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-crash");
    std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "conflict.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "conflict base"]);
    let run_dir = dir.join("run-crash");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-crash", None).unwrap();
    let alice =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    let bob = crate::crew::workspace::prepare_member(&mut trunk, &repo, "bob", &[], &[]).unwrap();
    std::fs::write(alice.path.join("conflict.txt"), "alice\n").unwrap();
    crate::crew::workspace::turn_commit(&alice, "run-crash", "inv-a").unwrap();
    std::fs::write(bob.path.join("conflict.txt"), "bob\n").unwrap();
    crate::crew::workspace::turn_commit(&bob, "run-crash", "inv-b").unwrap();
    crate::crew::workspace::integrate_member(&mut trunk, &alice, "inv-a", &[]).unwrap();

    // Simulate a crash in the middle of integrating bob: a real conflicted
    // merge is open in .trunk, but no integration record was written.
    let merge = Command::new("git")
        .current_dir(&trunk.path)
        .args(["merge", "--no-ff", "--no-edit", &bob.branch])
        .output()
        .unwrap();
    assert!(!merge.status.success());
    assert!(!git_stdout(&trunk.path, &["ls-files", "-u"]).is_empty());

    let reopened =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-crash", None).unwrap();
    assert_eq!(
        git_stdout(&reopened.path, &["ls-files", "-u"]),
        "",
        "ensure must abort the crashed trunk merge before reuse"
    );
    let trunk_status = git_stdout(&reopened.path, &["status", "--porcelain"]);
    assert_eq!(
        trunk_status
            .lines()
            .filter(|l| !l.ends_with("crew-trunk.json"))
            .count(),
        0,
        "trunk must have no tracked/merge dirt after crash recovery: {trunk_status}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_merge_land_preserves_trunk_as_second_parent() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-merge-land");
    let run_dir = dir.join("run-merge-land");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-merge", None).unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    std::fs::write(checkout.path.join("alice.txt"), "alice work\n").unwrap();
    crate::crew::workspace::turn_commit(&checkout, "run-merge", "inv-1").unwrap();
    crate::crew::workspace::integrate_member(&mut trunk, &checkout, "inv-1", &[]).unwrap();
    let trunk_before = trunk.state.trunk_head.clone();

    let landed = crate::crew::workspace::land_trunk(
        &mut trunk,
        crate::config::CrewLandMode::Merge,
        Some("crew merge land"),
    )
    .unwrap();
    let commit = landed.commit.unwrap();
    let parents = git_stdout(&repo, &["show", "-s", "--format=%P", &commit]);
    let parts: Vec<&str> = parents.split_whitespace().collect();
    assert_eq!(
        parts.len(),
        2,
        "merge land must have two parents: {parents}"
    );
    assert_eq!(parts[1], trunk_before);
    assert_eq!(git_stdout(&trunk.path, &["rev-parse", "HEAD"]), commit);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_remove_member_checkout_keeps_archive_branch() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-remove");
    let run_dir = dir.join("run-remove");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-remove", None).unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    std::fs::write(checkout.path.join("archived.txt"), "archive\n").unwrap();
    let turn = crate::crew::workspace::turn_commit(&checkout, "run-remove", "inv-1").unwrap();
    let archived_commit = turn.commit.clone().unwrap();

    assert!(crate::crew::workspace::remove_member_checkout(&run_dir, &repo, "alice").unwrap());
    assert!(!checkout.path.exists());
    assert_eq!(
        git_stdout(&repo, &["show", "-s", "--format=%H", &checkout.branch]),
        archived_commit,
        "member removal must keep the zori archive branch"
    );
    assert_eq!(
        git_stdout(
            &repo,
            &["show", &format!("{}:archived.txt", checkout.branch)]
        ),
        "archive"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_land_updates_non_checkedout_target_by_cas_ref() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-target-ref");
    git_ok(&repo, &["branch", "crew-target"]);
    let main_before = git_stdout(&repo, &["rev-parse", "HEAD"]);
    let run_dir = dir.join("run-target-ref");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk = crate::crew::workspace::CrewTrunk::ensure(
        &run_dir,
        &repo,
        "run-target-ref",
        Some("crew-target"),
    )
    .unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    std::fs::write(checkout.path.join("target.txt"), "target work\n").unwrap();
    crate::crew::workspace::turn_commit(&checkout, "run-target-ref", "inv-1").unwrap();
    crate::crew::workspace::integrate_member(&mut trunk, &checkout, "inv-1", &[]).unwrap();

    let landed =
        crate::crew::workspace::land_trunk(&mut trunk, crate::config::CrewLandMode::Squash, None)
            .unwrap();
    let commit = landed.commit.unwrap();
    assert_eq!(git_stdout(&repo, &["rev-parse", "crew-target"]), commit);
    assert_eq!(
        git_stdout(&repo, &["rev-parse", "HEAD"]),
        main_before,
        "the unrelated checked-out branch must not move"
    );
    assert!(
        !repo.join("target.txt").exists(),
        "landing a different target must not edit the original checkout"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_preserves_repo_relative_flow_cwd_inside_member_checkout() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-subdir");
    std::fs::create_dir_all(repo.join("crates/app")).unwrap();
    std::fs::write(repo.join("crates/app/file.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "crates/app/file.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "subdirectory"]);
    let flow_cwd = repo.join("crates/app");
    let run_dir = dir.join("run-subdir");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &flow_cwd, "run-subdir", None).unwrap();
    let checkout =
        crate::crew::workspace::prepare_member(&mut trunk, &flow_cwd, "alice", &[], &[]).unwrap();
    assert_eq!(
        checkout.cwd,
        checkout.path.join("crates/app"),
        "member execution cwd must mirror the flow cwd's repo-relative subdirectory"
    );
    assert!(checkout.cwd.join("file.txt").is_file());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_worktree_member_cwd_is_stable_across_turns() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-stable-cwd");
    let paths_log = dir.join("paths.txt");
    let script = format!("pwd >> '{}'; echo done", paths_log.display());
    let mut flow = crew_flow(
        "worktree-stable-cwd",
        Some(repo.clone()),
        vec![crew_task("alice", "writer", Some("A"), false)],
    );
    flow.harnesses.insert("writer".into(), sh_override(&script));
    flow.crew = Some(CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Worktree),
        ..Default::default()
    });

    let run_dir = dir.join("run-stable-cwd");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    for text in ["first", "second"] {
        let (_, _, invs) = coord
            .send_user_message(vec!["alice".into()], text.into(), None, false)
            .unwrap();
        wait_until(Duration::from_secs(8), || {
            emitter.read(|st| {
                st.crew
                    .as_ref()
                    .and_then(|c| c.invocation(&invs[0].id))
                    .is_some_and(|i| i.status == InvocationStatus::Done)
            })
        })
        .await;
    }

    let lines: Vec<String> = std::fs::read_to_string(&paths_log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines.len(), 2, "both turns must execute");
    assert_eq!(lines[0], lines[1], "member cwd must be stable across turns");
    assert!(
        lines[0].ends_with("worktrees/alice"),
        "unexpected member cwd: {}",
        lines[0]
    );

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_operator_resolved_member_conflict_integrates_on_next_turn() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-operator-resolve");
    std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
    git_ok(&repo, &["add", "conflict.txt"]);
    git_ok(&repo, &["commit", "-q", "-m", "conflict base"]);
    let run_dir = dir.join("run-operator-resolve");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut trunk =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-operator-resolve", None)
            .unwrap();
    let alice =
        crate::crew::workspace::prepare_member(&mut trunk, &repo, "alice", &[], &[]).unwrap();
    let bob = crate::crew::workspace::prepare_member(&mut trunk, &repo, "bob", &[], &[]).unwrap();
    std::fs::write(alice.path.join("conflict.txt"), "alice\n").unwrap();
    crate::crew::workspace::turn_commit(&alice, "run-operator-resolve", "inv-a").unwrap();
    std::fs::write(bob.path.join("conflict.txt"), "bob\n").unwrap();
    crate::crew::workspace::turn_commit(&bob, "run-operator-resolve", "inv-b").unwrap();
    crate::crew::workspace::integrate_member(&mut trunk, &alice, "inv-a", &[]).unwrap();
    let conflict =
        crate::crew::workspace::integrate_member(&mut trunk, &bob, "inv-b", &[]).unwrap();
    assert_eq!(
        conflict.status,
        crate::crew::model::IntegrationStatus::Conflict
    );
    assert!(!git_stdout(&bob.path, &["ls-files", "-u"]).is_empty());
    let land_err =
        crate::crew::workspace::land_trunk(&mut trunk, crate::config::CrewLandMode::Squash, None)
            .unwrap_err();
    assert!(
        format!("{land_err:#}").contains("unresolved crew integration conflict"),
        "{land_err:#}"
    );

    // Operator resolution happens directly in the member worktree: edit, add,
    // and close the already-open merge commit.
    std::fs::write(bob.path.join("conflict.txt"), "resolved\n").unwrap();
    git_ok(&bob.path, &["add", "conflict.txt"]);
    git_ok(&bob.path, &["commit", "--no-edit", "-q"]);

    let bob = crate::crew::workspace::prepare_member(&mut trunk, &repo, "bob", &[], &[]).unwrap();
    crate::crew::workspace::turn_commit(&bob, "run-operator-resolve", "inv-fix").unwrap();
    let integrated =
        crate::crew::workspace::integrate_member(&mut trunk, &bob, "inv-fix", &[]).unwrap();
    assert_eq!(
        integrated.status,
        crate::crew::model::IntegrationStatus::Integrated,
        "operator-resolved member branch must integrate cleanly: {integrated:?}"
    );
    assert_eq!(
        std::fs::read_to_string(trunk.path.join("conflict.txt")).unwrap(),
        "resolved\n"
    );
    let landed = crate::crew::workspace::land_trunk(
        &mut trunk,
        crate::config::CrewLandMode::Squash,
        Some("resolved crew land"),
    )
    .unwrap();
    assert!(
        landed.commit.is_some(),
        "land must be allowed once the conflict is superseded by integration"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("conflict.txt")).unwrap(),
        "resolved\n"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn crew_workspace_implicit_target_is_sticky_after_operator_switches_branch() {
    let (dir, repo) = worktree_repo_fixture("crew-worktree-sticky-target");
    let original_target = git_stdout(&repo, &["branch", "--show-current"]);
    let run_dir = dir.join("run-sticky-target");
    std::fs::create_dir_all(&run_dir).unwrap();
    crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-sticky", None).unwrap();
    git_ok(&repo, &["checkout", "-q", "-b", "operator-topic"]);

    let reopened =
        crate::crew::workspace::CrewTrunk::ensure(&run_dir, &repo, "run-sticky", None).unwrap();
    assert_eq!(reopened.target, original_target);
    assert_eq!(reopened.state.target, original_target);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_default_shared_mode_still_uses_original_checkout_without_trunk() {
    let (dir, repo) = worktree_repo_fixture("crew-default-shared");
    let script = "printf shared > shared.txt; echo done";
    let mut flow = crew_flow(
        "default-shared-crew",
        Some(repo.clone()),
        vec![crew_task("alice", "writer", Some("A"), false)],
    );
    flow.harnesses.insert("writer".into(), sh_override(script));
    // No `crew` block at all: the pre-P1 default shared execution must remain
    // byte-for-byte the operational model of existing Crews.
    flow.crew = None;

    let run_dir = dir.join("run-default-shared");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());
    let (_, _, invs) = coord
        .send_user_message(vec!["alice".into()], "write".into(), None, false)
        .unwrap();
    wait_until(Duration::from_secs(8), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs[0].id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;

    assert_eq!(
        std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
        "shared"
    );
    assert!(
        !run_dir.join("worktrees").exists(),
        "shared mode must not allocate member worktrees or a trunk"
    );
    emitter.read(|st| {
        let inv = st.crew.as_ref().unwrap().invocation(&invs[0].id).unwrap();
        assert!(inv.integration.is_none());
        assert!(inv.workspace_note.is_none());
    });

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------------------
// Crew failover: operator retry of a failed invocation with pair swap
// --------------------------------------------------------------------------

#[tokio::test]
async fn crew_retry_failed_invocation_swaps_pair_and_requeues() {
    let dir = temp_dir("retry-inv");
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();

    let mut flow = crew_flow(
        "retry-failover",
        Some(work),
        vec![crew_task("m1", "bad", Some("M1"), true)],
    );
    flow.harnesses
        .insert("bad".into(), sh_override("echo quota >&2; exit 1"));
    flow.harnesses
        .insert("good".into(), sh_override("echo recovered"));

    let run_dir = dir.join("run");
    let (emitter, tracked, coord) = build_crew_runtime(flow, &run_dir);
    let bg = tokio::spawn(coord.clone().run_loop());

    let (msg, _, invs) = coord
        .send_user_message(vec!["m1".into()], "do work".into(), None, false)
        .unwrap();
    let failed_id = invs[0].id.clone();

    wait_until(Duration::from_secs(10), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&failed_id))
                .is_some_and(|i| i.status == InvocationStatus::Failed)
        })
    })
    .await;

    // Pause dispatch so the retried invocation stays Queued for assertions.
    coord.set_paused(true).unwrap();

    // Retry with a harness swap: member pair updates through the ordinary
    // pending-task edit path and the new invocation records the new pair.
    let retried = coord
        .retry_invocation(
            &failed_id,
            Some(crate::crew::scheduler::CrewRetryPair {
                harness: Some("good".into()),
                model: None,
            }),
        )
        .unwrap();
    assert_ne!(retried.id, failed_id);
    assert_eq!(retried.status, InvocationStatus::Queued);
    assert_eq!(retried.member, "m1");
    assert_eq!(retried.trigger_message, msg.id);
    assert_eq!(retried.chain_id, invs[0].chain_id);
    assert_eq!(retried.harness, "good");
    assert!(retried.fresh_session);
    assert!(retried.operator_forced);
    assert_eq!(
        tracked.task("m1").unwrap().harness,
        "good",
        "pair swap must update the member's effective task"
    );
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        assert_eq!(st.nodes["m1"].harness, "good");
        assert!(crew.queues["m1"].contains(&retried.id));
        assert!(st.nodes["m1"].session.is_none());
        assert!(crew
            .messages
            .iter()
            .any(|m| { m.kind == CrewMessageKind::System && m.body.contains("retried on good") }));
        // The failed invocation itself stays Failed — history is preserved.
        assert_eq!(
            crew.invocation(&failed_id).unwrap().status,
            InvocationStatus::Failed
        );
    });

    // A second retry of the same trigger is rejected while one is in flight.
    let dup = coord.retry_invocation(&failed_id, None);
    assert!(matches!(
        dup,
        Err(crate::crew::CrewError::Conflict {
            code: "retry_in_flight",
            ..
        })
    ));

    // An unknown harness is rejected before anything is queued.
    let bad_pair = coord.retry_invocation(
        &failed_id,
        Some(crate::crew::scheduler::CrewRetryPair {
            harness: Some("nope".into()),
            model: None,
        }),
    );
    assert!(matches!(
        bad_pair,
        Err(crate::crew::CrewError::BadRequest {
            code: "invalid_pair",
            ..
        })
    ));

    // Unknown invocation id → not_found.
    let missing = coord.retry_invocation("inv-999999", None);
    assert!(matches!(
        missing,
        Err(crate::crew::CrewError::NotFound {
            code: "unknown_invocation",
            ..
        })
    ));

    // Resume dispatch: the retried invocation runs on the new pair and
    // completes, posting its result back through the normal finalize path.
    coord.set_paused(false).unwrap();
    wait_until(Duration::from_secs(10), || {
        emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&retried.id))
                .is_some_and(|i| i.status == InvocationStatus::Done)
        })
    })
    .await;
    emitter.read(|st| {
        let crew = st.crew.as_ref().unwrap();
        let inv = crew.invocation(&retried.id).unwrap();
        assert!(inv.result_message.is_some());
        assert_eq!(st.nodes["m1"].status, TaskStatus::Done);
    });

    tracked.shutdown();
    let _ = bg.await;
    let _ = std::fs::remove_dir_all(&dir);
}
