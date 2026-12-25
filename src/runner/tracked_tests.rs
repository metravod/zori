use super::*;
use crate::config::Task;
use crate::state::RunState;
use std::collections::BTreeMap;

fn echo_task(id: &str, deps: &[&str]) -> Task {
    Task {
        role: None,
        read_only: false,
        husky: None,
        view: None,
        skills: vec![],
        watchdog: None,
        id: id.into(),
        harness: "echo".into(),
        model: None,
        in_field: format!("say {id}"),
        out: None,
        depends_on: deps.iter().map(|s| s.to_string()).collect(),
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

fn codex_task(id: &str, in_field: &str) -> Task {
    Task {
        role: None,
        read_only: false,
        husky: None,
        view: None,
        skills: vec![],
        watchdog: None,
        id: id.into(),
        harness: "codex".into(),
        model: None,
        in_field: in_field.into(),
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

fn preview_flow(task: Task) -> Flow {
    Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "preview".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: None,
        max_parallel: None,
        permission_mode: None,
        tasks: vec![task],
        failover: None,
    }
}

// Review M10: dry-run interpolated with an empty ctx, so any documented
// path ref died with "unknown reference" — and it printed the codex argv
// without its `-C`, claiming a command that would never have run. The
// preview must resolve every path ref and reuse the drivers' cwd choice.
#[test]
fn dry_preview_resolves_path_refs_and_the_cwd_flag() {
    let flow = preview_flow(codex_task(
        "rev",
        "read ${run.dir}/x ${task.dir} ${task.work} ${project.dir}",
    ));
    let task = &flow.tasks[0];
    let (ctx, flag) = dry_preview(&flow, task);
    assert!(ctx.run_dir.is_some() && ctx.task_dir.is_some() && ctx.work_dir.is_some());
    assert!(
        ctx.project_dir.is_some(),
        "README: project.dir = flow cwd or zori's own"
    );
    let empty: HashMap<String, String> = HashMap::new();
    for key in [
        "${run.dir}",
        "${task.dir}",
        "${task.work}",
        "${project.dir}",
    ] {
        let r = interpolate(key, &empty, &empty, &ctx).unwrap_or_else(|e| panic!("{key}: {e}"));
        assert!(!r.is_empty(), "{key} rendered empty");
    }
    let flag = flag.expect("workspace: task passes the work dir as a flag");
    assert!(
        flag.ends_with("tasks/rev/work"),
        "flag path: {}",
        flag.display()
    );
    let conn = connectors::resolve("codex", None).unwrap();
    let sp = connectors::plan(&conn, task, "x", Some(&flag)).unwrap();
    assert!(
        sp.argv.windows(2).any(|w| w[0] == "-C"),
        "codex argv must carry -C: {:?}",
        sp.argv
    );
    // A dry run over the same flow must not error on the path refs (the
    // old shape returned Err("unknown reference '${task.work}'")).
    let plan = plan(&flow).unwrap();
    dry_run(&flow, &plan, &[], true).expect("dry_run survives path refs");
}

// Review M10: the README promises `${project.dir}` = "the flow cwd, or
// zori's own" — the drivers left it empty whenever flow.cwd was unset.
#[test]
fn project_dir_falls_back_to_zoris_own_dir() {
    let mut flow = preview_flow(codex_task("rev", "x"));
    let own = project_dir_of(&flow).expect("no cwd → zori's own dir");
    assert_eq!(own, artifacts::absolute(&std::env::current_dir().unwrap()));
    flow.cwd = Some(std::path::PathBuf::from("somewhere"));
    let p = project_dir_of(&flow).unwrap();
    assert!(
        p.to_string_lossy().ends_with("somewhere"),
        "flow cwd wins: {p:?}"
    );
}

/// A two-level echo flow: a → b. Build TrackedRun + initial RunState.
async fn tracked_fixture(dir: &std::path::Path) -> (TrackedRun, Emitter) {
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "tracked".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &["a"])],
        failover: None,
    };
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let sessions_dir = dir.join("sessions");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        sessions_dir.clone(),
    )
    .unwrap();
    let state = RunState::new(
        "tracked-1".into(),
        flow.name.clone(),
        "tracked.yml".into(),
        Some(out_dir),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    (tr, Emitter::new(state))
}

#[tokio::test]
async fn run_all_completes_nodes_in_order() {
    let dir = std::env::temp_dir().join(format!("zori-trk-all-{}", now_secs()));
    let (tr, em) = tracked_fixture(&dir).await;
    tr.run_all(&em).await;
    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Done);
    assert_eq!(s.nodes["b"].status, TaskStatus::Done);
    assert_eq!(s.status, crate::state::RunStatus::Completed);
    // Echo replies with its prompt; b's transcript has one agent turn.
    assert_eq!(s.nodes["a"].turns.len(), 1);
    assert_eq!(s.nodes["a"].turns[0].role, Role::Agent);
    let _ = std::fs::remove_dir_all(&dir);
}

async fn wait_node_status(em: &Emitter, id: &str, wanted: TaskStatus) {
    let mut rx = em.subscribe();
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            if em.snapshot().nodes[id].status == wanted {
                return;
            }
            let _ = rx.recv().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{id} did not reach {wanted:?}: {:?}",
            em.snapshot().nodes[id]
        )
    });
}

#[tokio::test]
async fn skipped_consumers_auto_return_after_blocker_repair() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("skipped-auto-return"));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("flaky.sh");
    let marker = dir.join("failed-once");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh
cat >/dev/null
if test ! -f '{marker}'; then
  touch '{marker}'
  printf 'producer quota exploded\n' >&2
  exit 7
fi
printf 'producer repaired\n'
",
            marker = marker.display()
        ),
    )
    .unwrap();
    let yaml = format!(
        r#"
name: skipped-auto-return
cwd: {cwd}
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 8
harnesses:
  flaky:
    command: [sh, "{script}"]
    prompt_via: stdin
tasks:
  - {{id: a, harness: flaky, in: produce}}
  - {{id: b, harness: echo, in: "use ${{steps.a.output}}", depends_on: [a]}}
  - {{id: c, harness: echo, in: "then ${{steps.b.output}}", depends_on: [b]}}
"#,
        cwd = dir.display(),
        script = script.display()
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Failed);
    assert_eq!(snap.nodes["b"].status, TaskStatus::Skipped);
    assert_eq!(snap.nodes["c"].status, TaskStatus::Skipped);

    tr.rerun(&em, "a").await.unwrap();
    wait_node_status(&em, "b", TaskStatus::Done).await;
    wait_node_status(&em, "c", TaskStatus::Done).await;
    let snap = em.snapshot();
    assert!(
        snap.nodes["b"].output.contains("producer repaired"),
        "{}",
        snap.nodes["b"].output
    );
    assert!(
        snap.nodes["c"].output.contains("producer repaired"),
        "the transitive consumer restarted without a manual stale sweep: {}",
        snap.nodes["c"].output
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn unblock_missing_dependency_feeds_placeholder_and_skips_its_patch() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("unblock-missing"));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "unblock-missing".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: Some(dir.clone()),
        default_timeout_secs: Some(8),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), {
            let mut task = echo_task("b", &["a"]);
            task.in_field = "use ${steps.a.output}".into();
            task
        }],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    em.set_status("a", TaskStatus::Failed);
    {
        let _admission = tr.lock_graph();
        tr.unblock_task_locked(&em, "b", &["a".into()]).unwrap();
    }
    assert_eq!(em.snapshot().nodes["b"].status, TaskStatus::Pending);
    assert_eq!(
        tr.effective_flow().tasks[1].allow_missing,
        vec!["a".to_string()],
        "the consumer-side override is part of the effective flow"
    );

    tr.launch(&em, "b").await;
    let snap = em.snapshot();
    assert_eq!(snap.nodes["b"].status, TaskStatus::Done);
    assert!(
        snap.nodes["b"].output.contains(&missing_output("a")),
        "the consumer receives the explicit placeholder: {}",
        snap.nodes["b"].output
    );

    // Even if the producer later has a successful delta, the explicit
    // `allow_missing` edge still excludes that delta from the consumer's
    // inherited patch list.
    em.set_status("a", TaskStatus::Done);
    let task = tr.task("b").unwrap();
    let missing = HashMap::from([("b".to_string(), vec!["a".to_string()])]);
    let patches = super::run::collect_patch_deps(&em.snapshot(), &task, &missing);
    assert!(
        patches.iter().all(|(id, _)| id != "a"),
        "missing producer patch must not be inherited: {patches:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- watchdog: the supervision loop, exercised on the echo probe ------
//
// Echo participates in supervision (its reply IS the rendered prompt /
// resume text), so the whole loop — verdict → nudge/auto-answer/park →
// resume → re-verdict — runs in CI without a model.

/// Build a TrackedRun + Emitter for an arbitrary flow (the watchdog
/// fixtures below need custom prompts/settings per test).
async fn supervised_fixture(dir: &std::path::Path, mut flow: Flow) -> (TrackedRun, Emitter) {
    // The watchdog fixtures test process behavior in the legacy workspace.
    // Give their YAML task literals a non-Git base instead of inheriting the
    // source checkout that happens to be running cargo test.
    if flow.cwd.is_none() {
        flow.cwd = Some(dir.to_path_buf());
    }
    // Most supervision fixtures predate failover and assert the terminal D3
    // outcome directly. Keep them deterministic on machines with a populated
    // personal Fleet; failover tests opt in explicitly through `flow.failover`.
    if flow.failover.is_none() {
        flow.failover = Some(crate::config::Failover {
            mode: Some(crate::config::FailoverMode::Off),
            ..Default::default()
        });
    }
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "sup-1".into(),
        flow.name.clone(),
        "sup.yml".into(),
        Some(out_dir),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    (tr, Emitter::new(state))
}

/// Real child processes emit harness events but deliberately exit zero.
/// Inspect both the DAG outcome and the persisted attempt reasons.
#[tokio::test]
async fn watchdog_checks_streams_before_unblocking_dependents() {
    let cases = [
        (
            "codex",
            r#"{"type":"thread.started","thread_id":"tid"}"#,
            "Empty",
            true,
        ),
        (
            "codex",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"working"}} "#,
            "before turn.completed",
            false,
        ),
        (
            "codex",
            r#"{"type":"turn.failed","error":{"message":"usage limit exceeded"}}"#,
            "usage limit exceeded",
            false,
        ),
        (
            "codex",
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"Starting"}}
{"type":"item.completed","item":{"type":"agent_message","text":"connection lost"}}
{"type":"turn.completed"}"#,
            "connection lost",
            false,
        ),
        (
            "claude",
            r#"{"type":"system","subtype":"init","session_id":"claude-id"}
{"type":"assistant","message":{"content":[{"type":"text","text":"Partial result"}]}}"#,
            "before result",
            false,
        ),
        (
            "claude",
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["model unavailable"]}"#,
            "model unavailable",
            false,
        ),
        ("pi", "garbage", "before agent_settled", false),
        (
            "pi",
            r#"{"type":"session","id":"wrong"}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Wrong conversation"}],"stopReason":"stop"}}
{"type":"agent_settled","aborted":false}"#,
            "did not confirm the requested session",
            false,
        ),
        (
            "pi",
            r#"{"type":"session","version":3,"id":"sid"}
{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Partial result"}],"stopReason":"stop"}}
{"type":"agent_end","willRetry":false}"#,
            "before agent_settled",
            false,
        ),
        (
            "pi",
            r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"No API key for provider"}}
{"type":"agent_end","willRetry":false}"#,
            "No API key for provider",
            false,
        ),
        (
            "qwen",
            r#"{"type":"assistant","session_id":"sid","message":{"content":[{"type":"text","text":"Partial result"}]}}"#,
            "before its result",
            false,
        ),
        (
            "qwen",
            r#"{"type":"result","is_error":true,"error":{"message":"Qwen authentication failed"}}"#,
            "Qwen authentication failed",
            false,
        ),
        (
            "agy",
            r#"{"event":"init","conversation_id":"conv-1"}
{"event":"step_update","step_update":{"conversation_id":"conv-1","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Partial result"}}"#,
            "before result",
            false,
        ),
        (
            "agy",
            r#"{"event":"result","result":{"conversation_id":"conv-1","status":"ERROR","response":"","error":"Antigravity authentication failed","num_turns":0}}"#,
            "Antigravity authentication failed",
            false,
        ),
    ];
    for (harness, stream, reason, resume) in cases {
        let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-watchdog-stream"));
        let command = vec![
            "/bin/sh".into(),
            "-c".into(),
            "echo \"$1\"".into(),
            "test".into(),
            stream.into(),
        ];
        let flow = Flow {
            mode: crate::config::FlowMode::Pipeline,
            crew: None,
            orchestration: None,
            skills: vec![],
            skills_dirs: vec![],
            team_context: None,
            name: "stream".into(),
            inputs: BTreeMap::new(),
            cwd: None,
            default_timeout_secs: Some(10),
            permission_mode: None,
            max_parallel: None,
            watchdog: None,
            harnesses: BTreeMap::from([(
                harness.into(),
                crate::config::HarnessOverride {
                    command: Some(command),
                    ..Default::default()
                },
            )]),
            tasks: vec![
                Task {
                    harness: harness.into(),
                    ..echo_task("a", &[])
                },
                echo_task("b", &["a"]),
            ],
            failover: None,
        };
        let (tr, em) = supervised_fixture(&dir, flow).await;
        tr.run_all(&em).await;
        let state = em.snapshot();
        assert_eq!(state.nodes["a"].exit_code, Some(0));
        assert_eq!(state.nodes["a"].status, TaskStatus::Failed);
        assert!(state.nodes["a"].stderr.contains(reason));
        assert_eq!(state.nodes["b"].status, TaskStatus::Skipped);
        let manifest: artifacts::Manifest =
            serde_json::from_slice(&std::fs::read(dir.join("run/manifest.json")).unwrap()).unwrap();
        let attempts = &manifest.tasks["a"].attempts;
        let same_pair_retry_expected = !(reason.contains("usage limit")
            || reason.contains("API key")
            || reason.contains("authentication failed")
            || reason == "Empty");
        assert_eq!(
            attempts.len(),
            if resume || same_pair_retry_expected {
                2
            } else {
                1
            },
            "{harness}: {reason}"
        );
        assert_eq!(
            attempts.contains_key("r1"),
            !resume && same_pair_retry_expected
        );
        for attempt in attempts.values() {
            assert_eq!(attempt.status, "failed");
            assert!(attempt.error.as_deref().unwrap().contains(reason));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A fake `pi`: records argv and the stdin prompt per call, answers the first
/// run with a clipped reply (so the watchdog nudges) and the resume with a
/// clean one. With LOSE=1, opening the saved id fails as in pi --session.
const FAKE_PI: &str = r#"
argv="$*"
while [ "$#" -gt 0 ]; do
    case "$1" in
        --session-dir) dir=$2; shift ;;
        --session|--session-id) sid=$2; shift ;;
    esac
    shift
done
prompt=$(cat)
if [ -f "$dir/$sid.argv1" ]; then
    printf '%s' "$argv" > "$dir/$sid.argv2"
    printf '%s' "$prompt" > "$dir/$sid.prompt2"
    if [ "$LOSE" = 1 ]; then
        echo "No session found matching '$sid'" >&2
        exit 1
    fi
    reply='resumed and finished'
else
    printf '%s' "$argv" > "$dir/$sid.argv1"
    printf '%s' "$prompt" > "$dir/$sid.prompt1"
    reply='working\n<response clipped>'
fi
printf '{"type":"session","version":3,"id":"%s","cwd":"%s"}\n' "$sid" "$PWD"
echo '{"type":"agent_start"}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Intermediate work"}],"stopReason":"toolUse"}}'
printf '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"%s"}],"stopReason":"stop"}}\n' "$reply"
echo '{"type":"agent_end","willRetry":false}'
echo '{"type":"agent_settled","aborted":false}'
"#;

#[tokio::test]
async fn pi_nudge_resumes_the_same_session_with_the_prompt_on_stdin() {
    for lose in [false, true] {
        let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-pi-resume"));
        let mut flow: Flow = serde_yaml::from_str(
            r#"
name: pi
tasks:
  - {id: a, harness: pi, model: anthropic/claude-sonnet-4-5, in: "@notes.md review", args: ["--thinking", "high"]}
  - {id: b, harness: echo, in: report, depends_on: [a]}
"#,
        )
        .unwrap();
        if lose {
            flow.tasks[0].env.insert("LOSE".into(), "1".into());
        }
        flow.harnesses.insert(
            "pi".into(),
            crate::config::HarnessOverride {
                command: Some(vec!["sh".into(), "-c".into(), FAKE_PI.into(), "pi".into()]),
                ..Default::default()
            },
        );
        let (tr, em) = supervised_fixture(&dir, flow).await;
        tr.run_all(&em).await;
        let state = em.snapshot();
        let a = &state.nodes["a"];
        let manifest: artifacts::Manifest =
            serde_json::from_slice(&std::fs::read(dir.join("run/manifest.json")).unwrap()).unwrap();
        let attempts = &manifest.tasks["a"].attempts;
        assert!(attempts.keys().any(|k| k.starts_with('t')), "{attempts:?}");
        if lose {
            assert!(
                attempts.values().any(|at| at.exit_code == Some(1)
                    && at
                        .error
                        .as_deref()
                        .is_some_and(|e| e.contains("exited with code 1"))),
                "{attempts:?}"
            );
            assert!(attempts.contains_key("r1"), "{attempts:?}");
            assert_eq!(a.status, TaskStatus::Failed);
            assert_eq!(state.nodes["b"].status, TaskStatus::Skipped);
            std::fs::remove_dir_all(dir).unwrap();
            continue;
        }
        let Some(SessionRef::Pi {
            sessions_dir,
            session_id,
        }) = &a.session
        else {
            panic!("pi session recorded: {:?}", a.session);
        };
        let read = |suffix: &str| {
            std::fs::read_to_string(sessions_dir.join(format!("{session_id}.{suffix}"))).unwrap()
        };
        let first = read("argv1");
        assert!(
            first.contains("--provider anthropic --model claude-sonnet-4-5"),
            "{first}"
        );
        assert!(
            first.contains("--thinking high --mode json --session-dir"),
            "{first}"
        );
        assert!(read("prompt1").starts_with("@notes.md review"));
        let second = read("argv2");
        assert!(
            second.contains(&format!("--session {session_id}")),
            "{second}"
        );
        assert!(second.contains("--thinking high"), "{second}");
        assert!(!second.contains("--model"), "{second}");
        assert!(
            read("prompt2").contains("was cut off"),
            "nudge rides on stdin"
        );
        assert_eq!(attempts.len(), 2, "{attempts:?}");
        assert_eq!(a.status, TaskStatus::Done, "{}", a.stderr);
        assert_eq!(a.output, "resumed and finished");
        assert!(state.nodes["b"].output.contains("resumed and finished"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn agy_streams_chunked_ask_and_resumes_conversation() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-agy-ask"));
    let log = dir.join("calls.log");
    let script = format!(
        r#"
prompt=$(cat)
printf 'ARGV:%s\nPROMPT:%s\n---\n' "$*" "$prompt" >> '{}'
case " $* " in
  *" --resume conv-agy-1 "*)
    printf '%s\n' \
      '{{"event":"init","conversation_id":"conv-agy-1"}}' \
      '{{"event":"step_update","step_update":{{"conversation_id":"conv-agy-1","step_index":2,"state":"ACTIVE","step_type":"agent_response","text_delta":"Picked "}}}}' \
      '{{"event":"step_update","step_update":{{"conversation_id":"conv-agy-1","step_index":2,"state":"DONE","step_type":"agent_response","text_delta":"option A.\n","usage":{{"input_tokens":20,"output_tokens":5,"thinking_tokens":2,"cache_read_tokens":10}}}}}}' \
      '{{"event":"result","result":{{"conversation_id":"conv-agy-1","status":"SUCCESS","response":"Picked option A.\n","num_turns":2,"usage":{{"input_tokens":120,"output_tokens":15,"thinking_tokens":5,"cache_read_tokens":10}}}}}}'
    ;;
  *)
    printf '%s\n' \
      '{{"event":"init","conversation_id":"conv-agy-1"}}' \
      '{{"event":"step_update","step_update":{{"conversation_id":"conv-agy-1","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"ASK: Pick "}}}}' \
      '{{"event":"step_update","step_update":{{"conversation_id":"conv-agy-1","step_index":1,"state":"DONE","step_type":"agent_response","text_delta":"A or B?\n","usage":{{"input_tokens":100,"output_tokens":10,"thinking_tokens":3,"cache_read_tokens":0}}}}}}' \
      '{{"event":"result","result":{{"conversation_id":"conv-agy-1","status":"SUCCESS","response":"ASK: Pick A or B?\n","num_turns":1,"usage":{{"input_tokens":100,"output_tokens":10,"thinking_tokens":3,"cache_read_tokens":0}}}}}}'
    ;;
esac
"#,
        log.display()
    );
    let mut flow: Flow = serde_yaml::from_str(
        r#"
name: agy-ask
default_timeout_secs: 10
tasks:
  - id: a
    harness: agy
    model: gemini-4-neon-high
    in: start
  - id: b
    harness: echo
    in: "got: ${steps.a.output}"
    depends_on: [a]
"#,
    )
    .unwrap();
    flow.harnesses.insert(
        "agy".into(),
        crate::config::HarnessOverride {
            command: Some(vec!["/bin/sh".into(), "-c".into(), script, "agy".into()]),
            ..Default::default()
        },
    );
    std::fs::create_dir_all(&dir).unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let tr = Arc::new(tr);
    let run = tokio::spawn({
        let tr = Arc::clone(&tr);
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });

    // Wait for the chunked ASK to park the node.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let st = em.snapshot();
        if st.nodes["a"].status == TaskStatus::Waiting {
            assert_eq!(st.nodes["a"].questions.len(), 1);
            assert_eq!(st.nodes["a"].questions[0].text, "Pick A or B?");
            assert!(matches!(
                st.nodes["a"].session,
                Some(SessionRef::Agy { ref conversation_id }) if conversation_id == "conv-agy-1"
            ));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "node did not park in Waiting: {:?}",
            st.nodes["a"].status
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Answer the parked question and let the resumed turn finish the DAG.
    tr.answer(&em, "a", "Use A").await.unwrap();
    run.await.unwrap();

    let st = em.snapshot();
    assert_eq!(st.nodes["a"].status, TaskStatus::Done);
    assert_eq!(st.nodes["a"].output, "Picked option A.\n");
    assert_eq!(st.nodes["b"].status, TaskStatus::Done);
    assert!(st.nodes["b"].output.contains("Picked option A."));
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("--model gemini-4-neon-high"), "{calls}");
    assert!(calls.contains("--resume conv-agy-1"), "{calls}");
    assert!(calls.contains("PROMPT:Use A"), "{calls}");
    // Cumulative metrics sum turn 1 (100/10/0/3) + turn 2 (20/5/10/2) without double-counting.
    let metrics = st.nodes["a"].metrics.as_ref().unwrap();
    assert_eq!(metrics.usage_source, "best-effort");
    assert_eq!(
        metrics.tokens,
        Some(crate::state::TokenUsage {
            input: 120,
            output: 15,
            cached: Some(10),
            reasoning: Some(5),
        })
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn text_cli_waits_for_operator_then_releases_review_and_recovers_old_turn() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("transcript-review"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: transcript-review
harnesses:
  text-cli:
    transcript_chat: true
    command:
      - sh
      - -c
      - |
        # Like a print-mode text CLI: without `-p` it starts an interactive
        # session and never prints a reply, so a follow-up must keep `-p`.
        test "$1" = -p || exit 6
        shift
        case "$1" in
          --prompt-file)
            grep -q 'original brief' "$2" && grep -q 'How would you like me to proceed?' "$2" &&
              grep -q 'use review.diff' "$2" || exit 8
            test "$3" = '--permission-mode' && test "$4" = auto || exit 9
            if grep -q 'second answer' "$2"; then
              echo 'review complete'
            elif grep -q 'respond after reload' "$2"; then
              exit 10
            else
              echo 'ASK: Which module?'
            fi
            ;;
          *)
            case "$1" in *'ASK_INLINE:'*) ;; *) exit 7 ;; esac
            echo 'ASK: How would you like me to proceed?'
            ;;
        esac
      - text-cli
    prompt_arg: -p
    prompt_file_flag: --prompt-file
    prompt_file_args: [-p]
tasks:
  - {id: swe, harness: text-cli, in: original brief, args: [--permission-mode, auto]}
  - {id: join, harness: echo, in: compare, depends_on: [swe]}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = tokio::spawn({
        let tr = tr.clone();
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });
    for (i, answer) in ["use review.diff", "second answer"].iter().enumerate() {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let s = em.snapshot();
                if s.nodes["swe"].status == TaskStatus::Waiting
                    && s.nodes["swe"].questions.len() == i + 1
                {
                    assert_eq!(s.nodes["join"].status, TaskStatus::Pending);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        tr.answer_question(&em, "swe", Some(i + 1), answer, None)
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(em.snapshot().nodes["join"]
        .output
        .contains("review complete"));
    let mut state = em.persistence_snapshot();
    assert!(
        state.nodes["swe"].output.is_empty(),
        "the persisted projection exercises journal-backed transcript recovery"
    );
    assert!(state.nodes["swe"]
        .questions
        .iter()
        .all(|q| q.closed && q.answer.is_some()));
    // Older saved runs have the same artifacts, but no session handle.
    state.nodes.get_mut("swe").unwrap().session = None;
    tr.restore_transcript_chats(&mut state);
    let reloaded = Emitter::new(state);
    tr.steer(&reloaded, "swe", "respond after reload", None)
        .await
        .unwrap();
    assert_eq!(reloaded.snapshot().nodes["swe"].status, TaskStatus::Done);
    assert_eq!(reloaded.snapshot().nodes["join"].status, TaskStatus::Stale);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
fn fake_acp_agent_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("acp")
        .join("fake_acp_agent.py")
}

#[cfg(unix)]
#[tokio::test]
async fn devin_acp_streams_reply_thoughts_tool_calls_usage_and_resumes_session() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-full"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-full
harnesses:
  devin:
    command: [python3, "{}", --mode, full]
tasks:
  - {{id: swe, harness: devin, in: read hello.txt}}
  - {{id: join, harness: echo, in: compare, depends_on: [swe]}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    let node = &snap.nodes["swe"];
    assert_eq!(node.status, TaskStatus::Done);
    assert_eq!(node.output, "ZORI-PROBE-CONTENT-7");
    assert_eq!(
        node.turns.iter().filter(|t| t.role == Role::Agent).count(),
        1,
        "streamed agent turn must not be duplicated at commit"
    );
    assert!(!node.thoughts.is_empty(), "agent_thought_chunk captured");
    assert_eq!(node.tool_calls.len(), 1);
    assert_eq!(node.tool_calls[0].status.as_deref(), Some("completed"));
    assert_eq!(node.tool_calls[0].exit_code, Some(0));
    assert!(
        node.progress.activity.starts_with("Last tool: "),
        "card activity shows Last tool: {:?}",
        node.progress.activity
    );
    let metrics = node.metrics.as_ref().expect("metrics recorded");
    assert_eq!(metrics.usage_source, "acp");
    let tokens = metrics.tokens.as_ref().expect("tokens recorded");
    assert!(tokens.input > 0 && tokens.output > 0);
    assert!(
        matches!(&node.session, Some(SessionRef::Acp { harness, id }) if harness == "devin" && id == "showy-redcurrant"),
        "ACP sessionId persisted: {:?}",
        node.session
    );
    assert!(snap.nodes["join"].output.contains("ZORI-PROBE-CONTENT-7"));

    // Steer resumes the saved session via `session/load` in a new process.
    tr.steer(&em, "swe", "follow up", None).await.unwrap();
    let after = em.snapshot();
    assert_eq!(after.nodes["swe"].status, TaskStatus::Done);
    assert_eq!(after.nodes["swe"].output, "ZORI-PROBE-CONTENT-7");
    assert!(
        matches!(&after.nodes["swe"].session, Some(SessionRef::Acp { harness, id }) if harness == "devin" && id == "showy-redcurrant")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn acp_harness_receives_zori_owned_execution_environment() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("acp-zori-env"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: acp-zori-env
harnesses:
  devin:
    command: [python3, "{}", --mode, env_echo]
tasks:
  - {{id: swe, harness: devin, in: report env}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    let node = &snap.nodes["swe"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    assert!(
        node.output.contains("/zori-owned/tmp/swe/r0"),
        "ACP child received controlled TMPDIR: {}",
        node.output
    );
    assert!(
        node.output.contains("/zori-owned/build/swe/cargo-target"),
        "ACP child received controlled CARGO_TARGET_DIR: {}",
        node.output
    );
    assert!(
        dir.join("run/zori-owned/inventory/swe/r0.json").is_file(),
        "ACP execution is inventoried"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_skips_redundant_config_setters() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("opencode-acp-noop-config"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: opencode-acp-noop-config
watchdog:
  unattended: true
harnesses:
  opencode:
    command: [python3, "{}", --mode, opencode]
tasks:
  - {{id: current_model, harness: opencode, model: opencode/big-pickle, in: first turn}}
  - {{id: current_effort, harness: opencode, model: zai-coding-plan/glm-5.4#medium, in: first turn}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    assert_eq!(snap.nodes["current_model"].status, TaskStatus::Done);
    assert_eq!(snap.nodes["current_effort"].status, TaskStatus::Done);
    assert_eq!(
        snap.nodes["current_model"].output,
        "OC model=opencode/big-pickle effort=medium mode=build dash=no prompt=1"
    );
    assert_eq!(
        snap.nodes["current_effort"].output,
        "OC model=zai-coding-plan/glm-5.4 effort=medium mode=build dash=no prompt=1"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_selects_config_streams_snapshots_and_accounts_cost_deltas() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("opencode-acp-full"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: opencode-acp-full
watchdog:
  unattended: true
harnesses:
  opencode:
    command: [python3, "{}", --mode, opencode]
tasks:
  - {{id: swe, harness: opencode, model: zai-coding-plan/glm-5.4#high, in: "- first dash-leading turn"}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    let node = &snap.nodes["swe"];
    assert_eq!(node.status, TaskStatus::Done);
    assert_eq!(
        node.output,
        "OC model=zai-coding-plan/glm-5.4 effort=high mode=build dash=yes prompt=1"
    );
    assert_eq!(
        node.turns.iter().filter(|t| t.role == Role::Agent).count(),
        1,
        "interleaved chunks must coalesce into exactly one agent turn"
    );
    assert!(
        node.thoughts
            .iter()
            .any(|t| t.text.contains("opencode thought")),
        "agent_thought_chunk is visible in thoughts, not downstream output"
    );
    assert_eq!(node.tool_calls.len(), 1);
    assert_eq!(
        node.tool_calls[0].output, "snapshot-1\nsnapshot-2\n",
        "OpenCode shell output is cumulative; newer snapshots replace older ones"
    );
    assert_eq!(node.tool_calls[0].status.as_deref(), Some("completed"));
    assert_eq!(node.tool_calls[0].exit_code, Some(0));

    let sid = match &node.session {
        Some(SessionRef::Acp { harness, id }) if harness == "opencode" => id.clone(),
        other => panic!("expected canonical OpenCode ACP session, got {other:?}"),
    };
    let metrics = node.metrics.as_ref().expect("metrics after first turn");
    assert_eq!(metrics.usage_source, "acp");
    let tokens = metrics.tokens.as_ref().expect("tokens after first turn");
    assert_eq!(tokens.input, 10);
    assert_eq!(tokens.output, 5);
    assert_eq!(tokens.cached, Some(4));
    assert_eq!(tokens.reasoning, Some(2));
    assert!(
        (metrics.cost_usd.expect("first turn cost") - 0.12).abs() < 1e-9,
        "first cumulative total is charged from a zero baseline"
    );
    assert!(
        (snap.acp_session_costs["opencode"][&sid] - 0.12).abs() < 1e-9,
        "raw cumulative cost baseline persisted: {:?}",
        snap.acp_session_costs
    );

    tr.steer(&em, "swe", "second turn after restart", None)
        .await
        .unwrap();
    let after = em.snapshot();
    let node = &after.nodes["swe"];
    assert_eq!(node.status, TaskStatus::Done);
    assert_eq!(
        node.output, "OC model=zai-coding-plan/glm-5.4 effort=high mode=build dash=no prompt=2",
        "load replay must not contaminate the live reply"
    );
    assert!(!node.output.contains("Remember codeword"));
    let metrics = node.metrics.as_ref().expect("metrics after restart");
    assert!(
        (metrics.cost_usd.expect("cost after restart") - 0.17).abs() < 1e-9,
        "cumulative OpenCode cost must be committed by delta (0.12 then +0.05), got {:?}",
        metrics.cost_usd
    );
    assert!(
        (after.acp_session_costs["opencode"][&sid] - 0.17).abs() < 1e-9,
        "new cumulative baseline persisted"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_legacy_resume_establishes_cost_baseline_without_charging_history() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("opencode-acp-legacy-cost"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: opencode-acp-legacy-cost
watchdog:
  unattended: true
harnesses:
  opencode:
    command: [python3, "{}", --mode, opencode]
tasks:
  - {{id: swe, harness: opencode, in: first turn}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let before = em.snapshot();
    let sid = match &before.nodes["swe"].session {
        Some(SessionRef::Acp { harness, id }) if harness == "opencode" => id.clone(),
        other => panic!("expected OpenCode ACP session, got {other:?}"),
    };

    // Simulate a state.json written by one-shot opencode: the session handle
    // survives migration, but no ACP cumulative-cost baseline exists yet.
    em.mutate(|st| {
        st.acp_session_costs
            .get_mut("opencode")
            .and_then(|sessions| sessions.remove(&sid));
    })
    .unwrap();
    tr.steer(&em, "swe", "second turn after legacy migration", None)
        .await
        .unwrap();
    let after = em.snapshot();
    let metrics = after.nodes["swe"].metrics.as_ref().expect("metrics");
    assert!(
        (metrics.cost_usd.expect("cost after legacy resume") - 0.12).abs() < 1e-9,
        "first cumulative total establishes a baseline but is not charged as new work: {:?}",
        metrics.cost_usd
    );
    assert!(
        (after.acp_session_costs["opencode"][&sid] - 0.17).abs() < 1e-9,
        "latest cumulative total is still persisted for the next restart"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_missing_session_falls_back_to_new_session() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("opencode-acp-load-fallback"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: opencode-acp-load-fallback
watchdog:
  unattended: true
harnesses:
  opencode:
    command: [python3, "{}", --mode, opencode_load_fail]
tasks:
  - {{id: swe, harness: opencode, in: first turn}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    assert_eq!(em.snapshot().nodes["swe"].status, TaskStatus::Done);
    tr.steer(&em, "swe", "second turn after expired session", None)
        .await
        .unwrap();
    let after = em.snapshot();
    assert_eq!(after.nodes["swe"].status, TaskStatus::Done);
    assert!(
        after.nodes["swe"].output.contains("prompt=2"),
        "fallback session completes the live prompt: {:?}",
        after.nodes["swe"].output
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_model_and_plan_selection_fail_before_prompt() {
    let agent = fake_acp_agent_path();
    for (name, mode, permission) in [
        ("opencode-acp-bad-model", "opencode_reject_model", ""),
        (
            "opencode-acp-bad-plan",
            "opencode_reject_mode",
            "permission_mode: plan,",
        ),
    ] {
        let dir = std::env::temp_dir().join(artifacts::new_run_id(name));
        let flow: Flow = serde_yaml::from_str(&format!(
            r#"
name: {name}
watchdog:
  unattended: true
  retry: 0
  nudges: 0
harnesses:
  opencode:
    command: [python3, "{}", --mode, {mode}]
tasks:
  - {{id: swe, harness: opencode, model: zai-coding-plan/glm-5.4, {permission} in: must not run}}
"#,
            agent.display()
        ))
        .unwrap();
        let (tr, em) = supervised_fixture(&dir, flow).await;
        tr.run_all(&em).await;
        let node = &em.snapshot().nodes["swe"];
        assert_eq!(node.status, TaskStatus::Failed, "{name}");
        assert!(
            node.output.is_empty(),
            "selection failure must happen before session/prompt: {:?}",
            node.output
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_permission_modes_are_client_approval_policy() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("opencode-acp-permission"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: opencode-acp-permission
watchdog:
  unattended: true
  ask: true
  nudges: 0
  retry: 0
harnesses:
  opencode:
    command: [python3, "{}", --mode, opencode_permission]
tasks:
  - {{id: bypass_task, harness: opencode, in: write file}}
  - {{id: default_task, harness: opencode, args: [--auto=false], in: write file}}
  - {{id: explicit_bypass, harness: opencode, permission_mode: bypass, args: [--auto=false], in: write file}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let snap = em.snapshot();
    assert_eq!(snap.nodes["bypass_task"].status, TaskStatus::Done);
    assert_eq!(
        snap.nodes["bypass_task"].output, "opencode-permission:allow_once",
        "Bypass auto-approves even when OpenCode still raises a permission request"
    );
    assert_eq!(snap.nodes["default_task"].status, TaskStatus::Done);
    assert_eq!(
        snap.nodes["default_task"].output, "opencode-permission:reject_once",
        "legacy --auto=false translates to unattended Default rejection"
    );
    assert_eq!(
        snap.nodes["explicit_bypass"].output, "opencode-permission:allow_once",
        "an explicit task permission_mode wins over legacy args"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_acp_interactive_bypass_autoapproves_and_default_waits_for_answer() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("opencode-acp-interactive-perm"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: opencode-acp-interactive-perm
harnesses:
  opencode:
    command: [python3, "{}", --mode, opencode_permission]
tasks:
  - {{id: bypass_task, harness: opencode, permission_mode: bypass, in: write file}}
  - {{id: default_task, harness: opencode, permission_mode: default, in: write file}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = tokio::spawn({
        let tr = tr.clone();
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });

    let qid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = em.snapshot();
            let bypass = &s.nodes["bypass_task"];
            let default = &s.nodes["default_task"];
            if bypass.status == TaskStatus::Done
                && default.status == TaskStatus::Waiting
                && !default.questions.is_empty()
            {
                return default.questions[0].id;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("interactive Default parked while Bypass completed");

    tr.answer_question(&em, "default_task", Some(qid), "reject_once", None)
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();

    let snap = em.snapshot();
    assert_eq!(
        snap.nodes["bypass_task"].output, "opencode-permission:allow_once",
        "OpenCode Bypass is a client-side auto-approval policy even interactively"
    );
    assert_eq!(snap.nodes["default_task"].status, TaskStatus::Done);
    assert_eq!(
        snap.nodes["default_task"].output,
        "opencode-permission:reject_once"
    );
    assert!(snap.nodes["default_task"]
        .questions
        .iter()
        .all(|q| q.closed));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn devin_acp_permission_request_prompts_operator_and_unblocks_agent() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-perm"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-perm
harnesses:
  devin:
    command: [python3, "{}", --mode, permission_reject]
tasks:
  - {{id: swe, harness: devin, in: write created.txt}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = tokio::spawn({
        let tr = tr.clone();
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });

    let qid = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = em.snapshot();
            let n = &s.nodes["swe"];
            if n.status == TaskStatus::Waiting && !n.questions.is_empty() {
                let q = &n.questions[0];
                assert!(
                    !q.options.is_empty(),
                    "permission options surfaced as ASK options"
                );
                return q.id;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("node parked on permission ASK");

    tr.answer_question(&em, "swe", Some(qid), "reject_once", None)
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();

    let final_snap = em.snapshot();
    let node = &final_snap.nodes["swe"];
    assert_eq!(node.status, TaskStatus::Done);
    assert_eq!(node.output, "permission:reject_once");
    assert!(node.questions.iter().all(|q| q.closed));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn devin_acp_operator_stop_sends_cancel_and_settles_stopped() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-cancel"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-cancel
harnesses:
  devin:
    command: [python3, "{}", --mode, cancel]
tasks:
  - {{id: swe, harness: devin, in: count slowly}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = tokio::spawn({
        let tr = tr.clone();
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = em.snapshot();
            if s.nodes["swe"].status == TaskStatus::Running
                && s.nodes["swe"].session.is_some()
                && !s.nodes["swe"].turns.is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("ACP turn started streaming");

    tr.stop_node("swe");
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap();

    let snap = em.snapshot();
    assert_eq!(snap.nodes["swe"].status, TaskStatus::Stopped);
    assert!(
        snap.nodes["swe"].output.contains("cancel_before_sigterm"),
        "expected session/cancel before SIGTERM, got {:?}",
        snap.nodes["swe"].output
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn devin_acp_dead_agent_during_permission_wait_exits_promptly() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-perm-eof"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-perm-eof
harnesses:
  devin:
    command: [python3, "{}", --mode, permission_eof]
tasks:
  - {{id: swe, harness: devin, in: die while waiting for permission}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;

    // Must detect EOF promptly (not hang until the attempt deadline or forever).
    tokio::time::timeout(Duration::from_secs(5), tr.run_all(&em))
        .await
        .expect("dead agent during permission wait must not hang");

    let snap = em.snapshot();
    let node = &snap.nodes["swe"];
    assert_eq!(node.status, TaskStatus::Failed);
    assert!(
        node.questions.iter().all(|q| q.closed),
        "permission question must be closed on agent EOF"
    );
    assert!(
        node.metrics.as_ref().is_some_and(|m| m.retries >= 1),
        "EOF during permission wait should trigger retry, got {:?}",
        node.metrics
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn devin_acp_permission_mode_calls_set_mode_and_unattended_respects_bypass() {
    let agent = fake_acp_agent_path();

    // 1. Default (unset) permission_mode maps to ACP `bypass`; explicit `plan` maps to `plan`.
    let dir1 = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-set-mode"));
    let flow1: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-set-mode
harnesses:
  devin:
    command: [python3, "{}", --mode, set_mode_echo]
tasks:
  - {{id: default_bypass, harness: devin, in: check mode}}
  - {{id: explicit_plan, harness: devin, permission_mode: plan, in: check mode}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr1, em1) = supervised_fixture(&dir1, flow1).await;
    tr1.run_all(&em1).await;
    let snap1 = em1.snapshot();
    assert_eq!(snap1.nodes["default_bypass"].output, "mode:bypass");
    assert_eq!(snap1.nodes["explicit_plan"].output, "mode:plan");
    std::fs::remove_dir_all(dir1).unwrap();

    // 2. Unattended mode: Bypass auto-approves `allow_once`; non-bypass rejects `reject_once`
    //    and increments `metrics.asks`.
    let dir2 = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-unattended-perm"));
    let flow2: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-unattended-perm
watchdog:
  enabled: true
  unattended: true
  ask: true
  nudges: 0
  retry: 0
  extend_on_progress: false
harnesses:
  devin:
    command: [python3, "{}", --mode, permission_reject]
tasks:
  - {{id: bypass_task, harness: devin, in: write file}}
  - {{id: safe_task, harness: devin, permission_mode: accept-edits, in: write file}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr2, em2) = supervised_fixture(&dir2, flow2).await;
    tr2.run_all(&em2).await;
    let snap2 = em2.snapshot();
    assert_eq!(snap2.nodes["bypass_task"].status, TaskStatus::Done);
    assert_eq!(snap2.nodes["bypass_task"].output, "permission:allow_once");
    assert_eq!(
        snap2.nodes["bypass_task"]
            .metrics
            .as_ref()
            .map_or(0, |m| m.asks),
        0
    );
    assert_eq!(snap2.nodes["safe_task"].status, TaskStatus::Done);
    assert_eq!(snap2.nodes["safe_task"].output, "permission:reject_once");
    assert_eq!(
        snap2.nodes["safe_task"]
            .metrics
            .as_ref()
            .map_or(0, |m| m.asks),
        1
    );
    std::fs::remove_dir_all(dir2).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn devin_acp_session_load_rpc_error_falls_back_to_new_session() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-load-fallback"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-load-fallback
harnesses:
  devin:
    command: [python3, "{}", --mode, load_fail]
tasks:
  - {{id: swe, harness: devin, in: first turn}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    assert_eq!(em.snapshot().nodes["swe"].status, TaskStatus::Done);

    // Steer invokes `session/load`, which returns RPC error -32001; runner must
    // fall back to `session/new` and complete cleanly.
    tr.steer(&em, "swe", "follow up after expired session", None)
        .await
        .unwrap();
    let after = em.snapshot();
    assert_eq!(after.nodes["swe"].status, TaskStatus::Done);
    assert_eq!(after.nodes["swe"].output, "recovered-new-session");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn devin_acp_eof_without_stop_reason_retries() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("devin-acp-eof"));
    let agent = fake_acp_agent_path();
    let flow: Flow = serde_yaml::from_str(&format!(
        r#"
name: devin-acp-eof
harnesses:
  devin:
    command: [python3, "{}", --mode, eof_on_prompt]
tasks:
  - {{id: swe, harness: devin, in: crash mid-turn}}
"#,
        agent.display()
    ))
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    let node = &snap.nodes["swe"];
    assert_eq!(node.status, TaskStatus::Failed);
    let metrics = node.metrics.as_ref().expect("metrics present");
    assert!(
        metrics.retries >= 1,
        "EOF without stopReason must trigger watchdog retry, got {metrics:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// `prompt_via: file` substitutes the prompt-file path into argv, but the
/// runs root is often relative (`zori-runs`) while the child's cwd is the
/// task work dir — a relative path makes the CLI exit before it reads the
/// prompt (a Devin node's watchdog restart died on `os error 2`). The
/// substituted path must be absolute.
#[tokio::test]
async fn file_prompt_path_is_absolute_under_a_relative_run_dir() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("file-prompt-rel"));
    std::fs::create_dir_all(&dir).unwrap();
    // A relative path to the same dir, resolved against the process cwd —
    // mirrors `zori-runs` without chdir (tests share the process cwd).
    let cwd = std::env::current_dir().unwrap();
    let mut rel = PathBuf::new();
    for _ in cwd.ancestors().skip(1) {
        rel.push("..");
    }
    rel.extend(dir.strip_prefix(Path::new("/")).unwrap().components());
    assert!(
        !rel.is_absolute(),
        "fixture must be relative: {}",
        rel.display()
    );
    let flow: Flow = serde_yaml::from_str(
        r#"
name: file-prompt-rel
harnesses:
  filecli:
    prompt_via: file
    prompt_file_flag: --prompt-file
    command: [sh, -c, 'cat "$1"']
tasks:
  - {id: t, harness: filecli, workspace: task, in: hello-prompt-marker}
"#,
    )
    .unwrap();
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(flow, plan, &[], rel.join("run"), dir.join("sessions")).unwrap();
    let state = RunState::new(
        "sup-1".into(),
        "file-prompt-rel".into(),
        "sup.yml".into(),
        Some(dir.join("run")),
        vec![vec!["t".to_string()]],
        &[("t".to_string(), "filecli".to_string(), None, false, vec![])],
    );
    let em = Emitter::new(state);
    tr.run_all(&em).await;
    let state = em.snapshot();
    assert_eq!(
        state.nodes["t"].status,
        TaskStatus::Done,
        "{:?}",
        state.nodes["t"].stderr
    );
    assert!(state.nodes["t"].output.contains("hello-prompt-marker"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn watchdog_extends_quiet_coddy_without_restarting_its_review() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("coddy-extension"));
    let mut flow: Flow = serde_yaml::from_str(
        r#"
name: extension
default_timeout_secs: 1
watchdog: {retry: 0}
tasks:
  - {id: review, harness: coddy, in: review}
  - {id: join, harness: echo, in: summary, depends_on: [review]}
"#,
    )
    .unwrap();
    // Real Coddy print sessions update this header after tool turns.
    // Keep stdout entirely silent until after the configured deadline.
    let script = r#"
while [ "$#" -gt 0 ]; do
  case "$1" in
    -session-id) sid=$2; shift ;;
    -sessions-dir) root=$2; shift ;;
  esac
  shift
done
mkdir -p "$root/$sid"
printf '{"messageCount":3,"messagesModTime":%s000000000}' "$(date +%s)" > "$root/$sid/session.json"
sleep 2
echo 'final review'
"#;
    flow.harnesses.insert(
        "coddy".into(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "sh".into(),
                "-c".into(),
                script.into(),
                "coddy".into(),
            ]),
            ..Default::default()
        },
    );
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let state = em.snapshot();
    assert_eq!(state.nodes["review"].status, TaskStatus::Done);
    assert!(state.nodes["join"].output.contains("final review"));
    assert!(state.nodes["review"]
        .turns
        .iter()
        .any(|t| t.role == Role::System && t.text.contains("Coddy session advanced")));
    let manifest: artifacts::Manifest =
        serde_json::from_slice(&std::fs::read(dir.join("run/manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest.tasks["review"].attempts.len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn watchdog_extends_partial_stdout_but_keeps_idle_and_strict_deadlines() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("output-extension"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: output-extension
default_timeout_secs: 1
watchdog: {retry: 0}
harnesses:
  writer:
    command: [sh, -c, 'printf partial; sleep 2; echo " result"']
  stalled:
    command: [sh, -c, 'echo diagnostic >&2; sleep 30']
tasks:
  - {id: streaming, harness: writer, in: go}
  - {id: strict, harness: writer, in: go, watchdog: {extend_on_progress: false}}
  - {id: idle, harness: stalled, in: go}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tokio::time::timeout(Duration::from_secs(12), tr.run_all(&em))
        .await
        .unwrap();
    let state = em.snapshot();
    assert_eq!(state.nodes["streaming"].output.trim(), "partial result");
    assert_eq!(state.nodes["streaming"].status, TaskStatus::Done);
    for id in ["strict", "idle"] {
        assert_eq!(state.nodes[id].status, TaskStatus::Failed);
        assert!(state.nodes[id].stderr.starts_with("TIMED OUT after 1s"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn coddy_step_cap_requests_one_summary_before_releasing_dependents() {
    let script = r#"
while [ "$#" -gt 0 ]; do
    case "$1" in
        -p) prompt=$2; shift ;;
        -session-id) session=$2; shift ;;
        -sessions-dir) sessions_dir=$2; shift ;;
    esac
    shift
done
if [ -f session ]; then
    test "$(cat session)" = "$sessions_dir/$session" || exit 7
    case "$prompt" in *ZORI_INCOMPLETE*) ;; *) exit 8 ;; esac
    case "$SUMMARY" in
        ok) echo 'final report'; exit 0 ;;
        partial) printf 'ZORI_INCOMPLETE\nTests still pending\n'; exit 0 ;;
        crash) exit 9 ;;
    esac
fi
echo "$sessions_dir/$session" > session
echo 'I have edited the file and will run tests.'
echo 'Stopped after 165 steps, the step limit set by agent.max_turns. The task may be unfinished: send a message to let the agent continue, or raise the limit.' >&2
"#;
    for (summary, nudges) in [
        ("ok", 1),
        ("partial", 2),
        ("cap_again", 2),
        ("crash", 2),
        ("off", 0),
    ] {
        let dir = std::env::temp_dir().join(artifacts::new_run_id("coddy-step-limit"));
        let mut flow: Flow = serde_yaml::from_str(
            r#"
name: step-limit
tasks:
  - {id: a, harness: coddy, in: implement}
  - {id: b, harness: echo, in: report, depends_on: [a]}
"#,
        )
        .unwrap();
        flow.tasks[0].env.insert("SUMMARY".into(), summary.into());
        flow.watchdog = Some(crate::config::Watchdog {
            nudges: Some(nudges),
            ..Default::default()
        });
        flow.harnesses.insert(
            "coddy".into(),
            crate::config::HarnessOverride {
                command: Some(vec![
                    "sh".into(),
                    "-c".into(),
                    script.into(),
                    "coddy".into(),
                ]),
                ..Default::default()
            },
        );
        let (tr, em) = supervised_fixture(&dir, flow).await;
        tr.run_all(&em).await;
        let state = em.snapshot();
        if summary == "ok" {
            assert_eq!(state.nodes["a"].status, TaskStatus::Done);
            assert!(state.nodes["b"].output.contains("final report"));
            assert!(!state.nodes["b"].output.contains("will run tests"));
        } else {
            assert_eq!(state.nodes["a"].status, TaskStatus::Failed, "{summary}");
            assert_eq!(state.nodes["b"].status, TaskStatus::Skipped);
            if summary == "partial" {
                assert!(state.nodes["a"].output.contains("Tests still pending"));
            }
        }
        let manifest: artifacts::Manifest =
            serde_json::from_slice(&std::fs::read(dir.join("run/manifest.json")).unwrap()).unwrap();
        let attempts = &manifest.tasks["a"].attempts;
        assert_eq!(attempts["r0"].exit_code, Some(0));
        assert!(attempts["r0"].error.as_deref().unwrap().contains("165"));
        assert_eq!(attempts.len(), if nudges == 0 { 1 } else { 2 });
        assert!(!attempts.contains_key("r1"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn inline_questions_arrive_live_and_resume_with_every_answer() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-inline"));
    let gate = dir.join("finish-turn");
    let script = r#"
for arg do
    if [ "$arg" = resume ]; then resumed=yes; fi
    last=$arg
done
echo '{"type":"thread.started","thread_id":"my-session"}'
if [ "$resumed" = yes ]; then
    case "$last" in
        *"Format? — CSV"*"Version? — second"*) ;;
        *) exit 4 ;;
    esac
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"Done"}}'
else
    echo '{"type":"item.completed","item":{"type":"command_execution","text":"ASK_INLINE: tool noise"}}'
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"ASK_INLINE: {\"question\":\"Format?\",\"options\":[\"CSV\",\"JSON\"]}"}}'
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"ASK_INLINE: Version?"}}'
    while [ ! -e "$GATE" ]; do sleep 0.02; done
    echo '{"type":"item.completed","item":{"type":"agent_message","text":"Finished the independent part"}}'
fi
echo '{"type":"turn.completed"}'
"#;
    let harness = crate::config::HarnessOverride {
        command: Some(vec![
            "/bin/sh".into(),
            "-c".into(),
            script.into(),
            "probe".into(),
        ]),
        ..Default::default()
    };
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        name: "inline".into(),
        inputs: BTreeMap::new(),
        cwd: None,
        watchdog: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: None,
        harnesses: BTreeMap::from([("codex".into(), harness)]),
        tasks: vec![
            Task {
                harness: "codex".into(),
                env: BTreeMap::from([("GATE".into(), gate.display().to_string())]),
                ..echo_task("a", &[])
            },
            echo_task("b", &["a"]),
        ],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let operator = async {
        let mut snapshots = em.subscribe();
        let live = loop {
            let s = em.snapshot();
            if s.nodes["a"].questions.len() == 2 {
                break s;
            }
            snapshots.recv().await.unwrap();
        };
        let q = &live.nodes["a"].questions;
        assert_eq!(live.nodes["a"].status, TaskStatus::Running);
        assert_eq!(q[0].options, ["CSV", "JSON"]);
        tr.answer_question(&em, "a", Some(q[1].id), "second", None)
            .unwrap();
        assert!(tr
            .answer_question(&em, "a", Some(q[1].id), "duplicate", None)
            .is_err());
        std::fs::write(&gate, "").unwrap();
        while em.snapshot().nodes["a"].status != TaskStatus::Waiting {
            snapshots.recv().await.unwrap();
        }
        // A subscriber arriving after the stream events still gets the pending question.
        let snap = em.snapshot();
        assert_eq!(
            snap.nodes["a"].questions[1].answer.as_deref(),
            Some("second")
        );
        assert_eq!(snap.nodes["b"].status, TaskStatus::Pending);
        tr.answer_question(&em, "a", Some(q[0].id), "CSV", None)
            .unwrap();
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(tr.run_all(&em), operator);
    })
    .await
    .unwrap();
    let final_state = em.snapshot();
    assert_eq!(final_state.nodes["a"].output, "Done");
    assert!(final_state.nodes["a"].questions.iter().all(|q| q.closed));
    assert_eq!(final_state.nodes["b"].status, TaskStatus::Done);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn watchdog_delivers_concurrent_answers_to_the_right_node() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-park-two"));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        name: "questions".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        permission_mode: None,
        default_timeout_secs: None,
        max_parallel: Some(2),
        watchdog: None,
        tasks: ["a", "b"]
            .into_iter()
            .map(|id| Task {
                skills: vec![],
                in_field: "ASK: format?".into(),
                ..echo_task(id, &[])
            })
            .collect(),
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let operator = async {
        while em
            .snapshot()
            .nodes
            .values()
            .any(|n| n.status != TaskStatus::Waiting)
        {
            tokio::task::yield_now().await;
        }
        tr.answer(&em, "b", "json").await.unwrap();
        while em.snapshot().nodes["b"].status != TaskStatus::Done {
            tokio::task::yield_now().await;
        }
        assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Waiting);
        tr.answer(&em, "a", "yaml").await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(tr.run_all(&em), operator);
    })
    .await
    .unwrap();
    assert_eq!(em.snapshot().nodes["a"].output, "yaml");
    assert_eq!(em.snapshot().nodes["b"].output, "json");
    std::fs::remove_dir_all(dir).unwrap();
}

/// A clipped reply is auto-nudged in the same session: the transcript
/// shows the [watchdog] system turn, the final output is the nudge reply,
/// and both attempts land in the manifest (`r0` + a `t<secs>` resume).
#[tokio::test]
async fn watchdog_nudges_a_clipped_reply() {
    let dir = std::env::temp_dir().join(format!("zori-wd-clip-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        name: "clipped".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        watchdog: None,
        tasks: vec![Task {
            // echo replies with its prompt → the reply carries the
            // clip marker → verdict Nudge → resume with the nudge
            // text → echo replies with THAT (clean) → Done.
            in_field: "working\n<response clipped>".into(),
            ..echo_task("a", &[])
        }],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let s = em.snapshot();
    assert_eq!(
        s.nodes["a"].status,
        TaskStatus::Done,
        "nudge rescued the reply"
    );
    let m = s.nodes["a"].metrics.as_ref().unwrap();
    assert_eq!((m.attempts, m.nudges, m.retries), (2, 1, 0));
    let roles: Vec<Role> = s.nodes["a"].turns.iter().map(|t| t.role).collect();
    assert_eq!(
        roles,
        vec![Role::Agent, Role::System, Role::Agent],
        "nudge is a system turn"
    );
    assert!(
        s.nodes["a"].turns[1].text.contains("[watchdog]"),
        "{}",
        s.nodes["a"].turns[1].text
    );
    assert!(
        s.nodes["a"].output.contains("cut off"),
        "final output is the nudge reply"
    );

    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let nonces: Vec<&String> = manifest.tasks["a"].attempts.keys().collect();
    assert_eq!(nonces.len(), 2, "both attempts recorded: {nonces:?}");
    assert!(nonces.iter().any(|n| n.starts_with('r')), "{nonces:?}");
    assert!(
        nonces.iter().any(|n| n.starts_with('t')),
        "the nudge is a resume attempt: {nonces:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An ASK parks the node (`waiting` + the question on `ask`), the level
/// barrier holds the dependent, and the operator's answer resumes the
/// session and completes the flow.
#[tokio::test]
async fn watchdog_parks_ask_and_answer_resumes() {
    let dir = std::env::temp_dir().join(format!("zori-wd-ask-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        name: "asks".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        watchdog: None,
        tasks: vec![
            Task {
                in_field: "starting\nASK: which report format?".into(),
                ..echo_task("a", &[])
            },
            echo_task("b", &["a"]),
        ],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;

    let driver = tokio::spawn({
        let tr = tr.clone();
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });

    // Wait for the park: status waiting, question published, dependent held.
    let parked = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let s = em.snapshot();
            if s.nodes["a"].status == TaskStatus::Waiting {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("node parks on ASK");
    assert_eq!(
        parked.nodes["a"].ask.as_deref(),
        Some("ASK: which report format?")
    );
    assert_eq!(
        parked.nodes["b"].status,
        TaskStatus::Pending,
        "barrier holds the dependent"
    );
    let m = parked.nodes["a"].metrics.as_ref().unwrap();
    assert_eq!((m.attempts, m.asks), (1, 1));
    assert_eq!(m.verdict.as_deref(), Some("ask"));
    assert_eq!(parked.status, crate::state::RunStatus::Running);

    // Answer from the "operator": the human turn lands, the session
    // resumes with the answer text (echo replies with it) → Done → b runs.
    tr.answer(&em, "a", "format: a short list").await.unwrap();
    driver.await.unwrap();

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Done);
    assert_eq!(s.nodes["a"].ask, None, "question cleared");
    assert_eq!(s.nodes["a"].output, "format: a short list");
    let roles: Vec<Role> = s.nodes["a"].turns.iter().map(|t| t.role).collect();
    assert_eq!(
        roles,
        vec![Role::Agent, Role::System, Role::Human, Role::Agent],
        "{roles:?}"
    );
    assert_eq!(
        s.nodes["b"].status,
        TaskStatus::Done,
        "dependent ran after the answer"
    );
    assert_eq!(s.status, crate::state::RunStatus::Completed);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Unattended mode: no parking — the question gets the canned auto-answer
/// as a system turn, the session continues, the run completes alone.
#[tokio::test]
async fn watchdog_unattended_auto_answers() {
    let dir = std::env::temp_dir().join(format!("zori-wd-night-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        name: "night".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        watchdog: Some(crate::config::Watchdog {
            unattended: Some(true),
            ..Default::default()
        }),
        tasks: vec![Task {
            in_field: "asking\nASK: what should I do?".into(),
            ..echo_task("a", &[])
        }],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let s = em.snapshot();
    assert_eq!(
        s.nodes["a"].status,
        TaskStatus::Done,
        "no parking overnight"
    );
    assert_eq!(s.nodes["a"].ask, None);
    let m = s.nodes["a"].metrics.as_ref().unwrap();
    assert_eq!((m.attempts, m.asks, m.nudges), (2, 1, 0));
    let sys: Vec<&str> = s.nodes["a"]
        .turns
        .iter()
        .filter(|t| t.role == Role::System)
        .map(|t| t.text.as_str())
        .collect();
    assert!(sys.iter().any(|t| t.contains("auto-answering")), "{sys:?}");
    assert_eq!(
        s.nodes["a"].output,
        crate::watchdog::AUTO_ANSWER,
        "echo replied with the canned answer"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn parked_coddy_releases_capacity_and_records_the_question_turn() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("parked-coddy"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: parked
max_parallel: 1
watchdog: {retry: 0, nudges: 0, ask: true}
harnesses:
  coddy:
    command:
      - sh
      - -c
      - |
        while [ "$#" -gt 0 ]; do
          case "$1" in
            --permission-mode) mode=$2; shift ;;
            -no-stdin) headless=yes ;;
            -p) prompt=$2; shift ;;
          esac
          shift
        done
        test "$mode:$headless" = bypass:yes || exit 12
        if [ "$prompt" = "Use CSV" ]; then
          echo 'Final answer in CSV'
        else
          echo 'ASK: Which format?'
        fi
      - coddy
tasks:
  - {id: a, harness: coddy, in: Ask about the format}
  - {id: a-join, harness: echo, in: Combine, depends_on: [a]}
  - {id: b, harness: echo, in: Independent}
  - {id: b-join, harness: echo, in: Continue, depends_on: [b]}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = tokio::spawn({
        let (tr, em) = (tr.clone(), em.clone());
        async move { tr.run_all(&em).await }
    });
    let wait_for = |id: &'static str, status| {
        let emitter = em.clone();
        async move {
            let mut rx = emitter.subscribe();
            tokio::time::timeout(Duration::from_secs(5), async {
                while emitter.snapshot().nodes[id].status != status {
                    let _ = rx.recv().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{id}: {:?}", emitter.snapshot().nodes[id]));
        }
    };

    wait_for("a", TaskStatus::Waiting).await;
    wait_for("b-join", TaskStatus::Done).await;
    // This one was added only once the question held the node, so it cannot
    // have snuck through the semaphore before the asking process.
    tr.apply_patch(
        &em,
        &GraphPatch {
            add: vec![echo_task("live", &[])],
            ..Default::default()
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), tr.launch(&em, "live"))
        .await
        .unwrap();

    let parked = em.snapshot();
    let node = &parked.nodes["a"];
    assert_eq!(parked.nodes["a-join"].status, TaskStatus::Pending);
    assert_eq!(parked.nodes["live"].status, TaskStatus::Done);
    assert_eq!(node.status, TaskStatus::Waiting);
    assert_eq!(node.finished_at, None);
    assert_eq!(node.attempts.len(), 1);
    let first = &node.attempts[0];
    assert_eq!(first.status.as_deref(), Some("waiting"));
    assert_eq!(first.waiting_ended_at, None);
    let meta: AttemptMeta =
        serde_json::from_slice(&std::fs::read(dir.join("run/tasks/a/r0/meta.json")).unwrap())
            .unwrap();
    let manifest = tr.art.manifest.snapshot();
    let indexed = &manifest.tasks["a"].attempts["r0"];
    assert_eq!(meta.status, indexed.status);
    assert_eq!(meta.status, "waiting");
    assert_eq!(meta.details.verdict.as_deref(), Some("ask"));
    assert_eq!(indexed.details.verdict, meta.details.verdict);
    assert_eq!(meta.started_at, Some(first.started_at));
    assert_eq!(meta.ended_at, first.ended_at);
    let process = meta.details.process.unwrap();
    assert_eq!(process.code, Some(0));
    assert_eq!(Some(process.exited_at), first.execution_ended_at);
    assert_eq!(
        meta.runtime.unwrap().zori_version,
        env!("CARGO_PKG_VERSION")
    );

    tr.answer(&em, "a", "Use CSV").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    let finished = em.snapshot();
    assert_eq!(finished.nodes["a"].status, TaskStatus::Done);
    assert!(finished.nodes["a"].finished_at.is_some());
    assert_eq!(finished.nodes["a"].attempts.len(), 2);
    assert!(finished.nodes["a"].attempts[0].waiting_ended_at.is_some());
    assert!(finished.nodes["a-join"]
        .output
        .contains("Final answer in CSV"));
    let manifest = tr.art.manifest.snapshot();
    let resume = manifest.tasks["a"]
        .attempts
        .iter()
        .find(|(nonce, _)| nonce.starts_with('t'))
        .unwrap();
    assert_eq!(resume.1.details.verdict.as_deref(), Some("accepted"));
    for nonce in ["r0", resume.0] {
        let path = tr.art.dirs.attempt_dir("a", nonce).join("meta.json");
        let meta: AttemptMeta = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(
            meta.argv
                .iter()
                .filter(|arg| *arg == "--permission-mode")
                .count(),
            1
        );
        assert!(meta
            .argv
            .windows(2)
            .any(|args| args == ["--permission-mode", "bypass"]));
        assert!(meta.argv.iter().any(|arg| arg == "-no-stdin"));
    }
    // A bulk refresh follows the same readiness rule.
    em.mutate(|st| {
        for id in ["a", "b"] {
            st.nodes.get_mut(id).unwrap().status = TaskStatus::Stale;
        }
    })
    .unwrap();
    let mut updates = em.subscribe();
    let refresh = tokio::spawn({
        let (tr, em) = (tr.clone(), em.clone());
        async move { tr.rerun_stale(&em).await }
    });
    wait_for("a", TaskStatus::Waiting).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = em.snapshot();
            let join = &snapshot.nodes["b-join"];
            if join.status == TaskStatus::Done && join.attempts.len() == 2 {
                break;
            }
            let _ = updates.recv().await;
        }
    })
    .await
    .expect("the independent stale branch refreshed while a was parked");
    tr.answer(&em, "a", "Use CSV").await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), refresh)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(em.snapshot().nodes["a-join"].attempts.len(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A failed attempt is retried from scratch within budget: attempts r0
/// AND r1 land in the manifest, the [watchdog] retry turn is recorded,
/// and the node ends Failed once the budget is spent.
#[tokio::test]
async fn watchdog_retries_a_failed_attempt_from_scratch() {
    let dir = std::env::temp_dir().join(format!("zori-wd-retry-{}", now_secs()));
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "always-false".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec!["/usr/bin/false".to_string()]),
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
        name: "retry".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        watchdog: None, // defaults: retry 1
        tasks: vec![Task {
            harness: "always-false".into(),
            in_field: "do something".into(),
            ..echo_task("a", &[])
        }],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let mut updates = em.subscribe();
    let saw_retry_queue = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let monitor = {
        let em = em.clone();
        let saw_retry_queue = saw_retry_queue.clone();
        tokio::spawn(async move {
            while let Ok(_notice) = updates.recv().await {
                let snapshot = em.snapshot();
                let node = &snapshot.nodes["a"];
                if node.status == TaskStatus::Queued && node.attempts.len() == 1 {
                    saw_retry_queue.store(true, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(node.started_at, None);
                }
                if node.status.is_terminal() {
                    assert_eq!(
                        node.attempts.len(),
                        2,
                        "the first verdict cannot settle the node"
                    );
                } else {
                    assert_eq!(node.finished_at, None);
                }
            }
        })
    };
    tr.run_all(&em).await;
    monitor.abort();
    assert!(saw_retry_queue.load(std::sync::atomic::Ordering::SeqCst));

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Failed);
    assert!(
        s.nodes["a"]
            .turns
            .iter()
            .any(|t| t.role == Role::System && t.text.contains("exit 1")),
        "{:?}",
        s.nodes["a"]
            .turns
            .iter()
            .map(|t| t.text.clone())
            .collect::<Vec<_>>()
    );

    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    for record in manifest.tasks["a"].attempts.values() {
        assert_eq!(record.status, "failed");
        assert_eq!(record.details.verdict.as_deref(), Some("retry"));
        assert_eq!(record.details.process.as_ref().unwrap().code, Some(1));
    }
    let mut nonces: Vec<String> = manifest.tasks["a"].attempts.keys().cloned().collect();
    nonces.sort();
    assert_eq!(
        nonces,
        vec!["r0".to_string(), "r1".to_string()],
        "exactly one retry: {nonces:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A provider-quota failure is deterministic on the same pair: the watchdog
/// must not spend its retry budget there, and the structured class must land
/// in meta.json, manifest.json and node metrics.
#[tokio::test]
async fn provider_quota_failure_is_classified_and_not_retried_on_the_same_pair() {
    let dir = std::env::temp_dir().join(format!("zori-wd-quota-{}", now_secs()));
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "quota-false".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "/bin/sh".into(),
                "-c".into(),
                "echo 'You’ve hit your usage limit. Your limit will reset at 18:00 UTC.' >&2; exit 1".into(),
            ]),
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
        name: "quota-no-retry".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        watchdog: None, // defaults would allow one retry for a transient crash
        tasks: vec![Task {
            harness: "quota-false".into(),
            in_field: "do something".into(),
            ..echo_task("a", &[])
        }],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    let node = &snap.nodes["a"];
    assert_eq!(node.status, TaskStatus::Failed);
    assert_eq!(
        node.attempts.len(),
        1,
        "quota must not burn a same-pair retry: {:?}",
        node.attempts
    );
    let failure = node
        .metrics
        .as_ref()
        .and_then(|metrics| metrics.last_failure.clone())
        .expect("node metrics carry the classified failure");
    assert_eq!(failure.class, crate::watchdog::FailureClass::ProviderQuota);
    assert!(failure.summary.contains("usage limit"), "{failure:?}");
    assert!(
        node.turns.iter().any(|turn| {
            turn.role == Role::System
                && turn
                    .text
                    .contains("not retryable on the same harness/model")
        }),
        "the no-retry decision must be visible in the transcript: {:?}",
        node.turns
    );

    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let record = &manifest.tasks["a"].attempts["r0"];
    assert_eq!(
        record.details.failure.as_ref().map(|f| f.class),
        Some(crate::watchdog::FailureClass::ProviderQuota)
    );
    let meta: AttemptMeta =
        serde_json::from_slice(&std::fs::read(dir.join("run/tasks/a/r0/meta.json")).unwrap())
            .unwrap();
    assert_eq!(
        meta.details.failure.as_ref().map(|f| f.class),
        Some(crate::watchdog::FailureClass::ProviderQuota)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fresh retry is a new process, but it is not a reset of the operator's
/// decisions: answered questions and later human clarifications are carried
/// into the reconstructed prompt exactly once.
#[tokio::test]
async fn fresh_retry_prompt_preserves_operator_clarifications() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-retry-context"));
    let flow: Flow = serde_yaml::from_str(r#"
name: retry-context
watchdog: {retry: 1, nudges: 0}
harnesses:
  codex:
    command:
      - sh
      - -c
      - |
        if [ -f asked ]; then exit 7; fi
        touch asked
        echo '{"type":"thread.started","thread_id":"session"}'
        echo '{"type":"item.completed","item":{"type":"agent_message","text":"ASK: Which checkout?"}}'
        echo '{"type":"turn.completed"}'
tasks:
  - {id: a, harness: codex, in: implement the original plan}
"#).unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let operator = async {
        let mut rx = em.subscribe();
        while em.snapshot().nodes["a"].status != TaskStatus::Waiting {
            rx.recv().await.unwrap();
        }
        tr.answer(&em, "a", "Use checkout B").await.unwrap();
        em.append_turn("a", Role::Human, "Keep the deployment local");
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(tr.run_all(&em), operator);
    })
    .await
    .unwrap();
    let task_dir = dir.join("run/tasks/a");
    let prompt =
        |nonce: &str| std::fs::read_to_string(task_dir.join(nonce).join("prompt.txt")).unwrap();
    let retry = prompt("r1");
    for text in [
        "implement the original plan",
        "Which checkout?",
        "Use checkout B",
        "Keep the deployment local",
    ] {
        assert_eq!(retry.matches(text).count(), 1, "{retry}");
    }
    assert!(!prompt("r0").contains("Use checkout B"));
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Failed);

    // A manual restart gets its own retry budget and context boundary.
    tr.rerun(&em, "a").await.unwrap();
    for nonce in ["r0-2", "r1-2"] {
        let text = prompt(nonce);
        assert!(
            !text.contains("Use checkout B") && !text.contains("Keep the deployment local"),
            "{text}"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Postmortem bug 1 (tracked driver): both dead zori-review nodes showed
/// `error: null` with empty stderr. A failed tracked attempt now names
/// its cause in the manifest, on the node, and in `err.txt`.
#[tokio::test]
async fn tracked_failed_attempt_records_the_reason() {
    let dir = std::env::temp_dir().join(format!("zori-trk-fail-{}", now_secs()));
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "exit3".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "echo boom >&2; exit 3".to_string(),
            ]),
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
        watchdog: Some(crate::config::Watchdog {
            nudges: Some(0),
            retry: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "trk-fail".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![Task {
            harness: "exit3".into(),
            in_field: "get to work".into(),
            ..echo_task("a", &[])
        }],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Failed);
    assert!(
        s.nodes["a"].stderr.contains("boom"),
        "node stderr kept: {:?}",
        s.nodes["a"].stderr
    );

    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let att = &manifest.tasks["a"].attempts["r0"];
    assert_eq!(
        att.error.as_deref(),
        Some("exited with code 3"),
        "manifest names the exit code"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A timeout leaves a `TIMED OUT` line on the node and in `err.txt`,
/// with the reason in the manifest's `error` field.
#[tokio::test]
async fn tracked_timeout_records_the_reason() {
    let dir = std::env::temp_dir().join(format!("zori-trk-timeout-{}", now_secs()));
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "hanger".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "bash".to_string(),
                "-c".to_string(),
                "exec -a zori-probe-trk-hanger sleep 300".to_string(),
            ]),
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
        watchdog: Some(crate::config::Watchdog {
            nudges: Some(0),
            retry: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "trk-timeout".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(2),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![Task {
            harness: "hanger".into(),
            in_field: "sleepy".into(),
            ..echo_task("a", &[])
        }],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let finished = tokio::time::timeout(Duration::from_secs(20), tr.run_all(&em)).await;
    assert!(
        finished.is_ok(),
        "run_all must return after its own timeout"
    );

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Failed);
    assert!(
        s.nodes["a"].stderr.starts_with("TIMED OUT after 2s"),
        "node stderr carries the timeout reason: {:?}",
        s.nodes["a"].stderr
    );

    let m = s.nodes["a"].metrics.as_ref().unwrap();
    assert_eq!((m.timeouts, m.attempts), (1, 1));
    assert!(m.secs >= 2, "{m:?}");
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let att = &manifest.tasks["a"].attempts["r0"];
    assert_eq!(
        att.error.as_deref(),
        Some("TIMED OUT after 2s (killed with its process group)"),
        "manifest names the timeout"
    );
    let err = std::fs::read_to_string(dir.join("run/tasks/a/r0/err.txt")).unwrap();
    assert!(
        err.starts_with("TIMED OUT after 2s"),
        "err.txt carries the reason: {err:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `ask_timeout_secs` bounds the park: no answer in time → the node fails
/// honestly (and the cascade would skip its dependents).
#[tokio::test]
async fn watchdog_ask_timeout_fails_the_node() {
    let dir = std::env::temp_dir().join(format!("zori-wd-tmo-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        name: "tmo".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        watchdog: Some(crate::config::Watchdog {
            ask_timeout_secs: Some(1),
            ..Default::default()
        }),
        tasks: vec![
            Task {
                in_field: "ASK: so what?".into(),
                ..echo_task("a", &[])
            },
            echo_task("b", &["a"]),
        ],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let s = em.snapshot();
    assert_eq!(
        s.nodes["a"].status,
        TaskStatus::Failed,
        "timeout fails the parked node"
    );
    assert!(
        s.nodes["a"].stderr.contains("watchdog"),
        "{}",
        s.nodes["a"].stderr
    );
    assert_eq!(
        s.nodes["b"].status,
        TaskStatus::Skipped,
        "cascade skips the dependent"
    );
    let m = s.nodes["a"].metrics.as_ref().unwrap();
    assert_eq!((m.timeouts, m.asks, m.attempts), (1, 1, 1));
    assert_eq!(s.status, crate::state::RunStatus::Failed);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The `prompt` harness in the tracked driver: the starting block runs
/// scripted (no process), its text becomes the node output, and the
/// dependent receives it as a `# prompt` section via the dep edge.
#[tokio::test]
async fn prompt_block_runs_scripted_and_feeds_dependents() {
    let dir = std::env::temp_dir().join(format!("zori-trk-prompt-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "prompted".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![
            Task {
                harness: "prompt".into(),
                in_field: "Shared task text".into(),
                ..echo_task("prompt", &[])
            },
            Task {
                depends_on: vec!["prompt".into()],
                allow_missing: vec![],
                failover: None,
                ..echo_task("worker", &["prompt"])
            },
        ],
        failover: None,
    };
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "prompted-1".into(),
        flow.name.clone(),
        "prompted.yml".into(),
        Some(out_dir),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    let em = Emitter::new(state);
    tr.run_all(&em).await;
    let s = em.snapshot();
    assert_eq!(s.nodes["prompt"].status, TaskStatus::Done);
    assert_eq!(s.nodes["prompt"].output, "Shared task text");
    assert_eq!(s.nodes["worker"].status, TaskStatus::Done);
    // The worker's echo reply is its prompt: `in` + the fed section.
    assert!(
        s.nodes["worker"]
            .output
            .contains("# prompt\nShared task text"),
        "dep edge fed the prompt text: {:?}",
        s.nodes["worker"].output
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A flow of independent bash "sleepers" (all in level 0): each reads its
/// tag from stdin, appends `start-<tag>` to a shared log, sleeps a second,
/// then appends `end-<tag>`. The log's shape is the concurrency probe —
/// no wall-clock timing to go flaky.
async fn sleeper_fixture(
    dir: &std::path::Path,
    ids: &[&str],
    max_parallel: Option<usize>,
) -> (TrackedRun, Emitter, std::path::PathBuf) {
    use crate::config::HarnessOverride;
    let log = dir.join("log.txt");
    let script = format!(
        "read tag; echo \"start-$tag\" >> \"{log}\"; sleep 1; echo \"end-$tag\" >> \"{log}\"",
        log = log.display()
    );
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "sleeper".to_string(),
        HarnessOverride {
            command: Some(vec!["bash".to_string(), "-c".to_string(), script]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    let tasks: Vec<Task> = ids
        .iter()
        .map(|id| Task {
            skills: vec![],
            id: id.to_string(),
            harness: "sleeper".into(),
            in_field: id.to_string(),
            depends_on: vec![],
            allow_missing: vec![],
            failover: None,
            ..echo_task(id, &[])
        })
        .collect();
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "sleepers".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel,
        tasks,
        failover: None,
    };
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let sessions_dir = dir.join("sessions");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        sessions_dir,
    )
    .unwrap();
    let state = RunState::new(
        "sleepers-1".into(),
        flow.name.clone(),
        "sleepers.yml".into(),
        Some(out_dir),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    (tr, Emitter::new(state), log)
}

/// Same-level siblings must run concurrently: with no `max_parallel`, all
/// starts land in the log before any end — impossible if `run_all` still
/// awaited each node before spawning the next.
#[tokio::test]
async fn run_all_runs_level_siblings_concurrently() {
    let dir = std::env::temp_dir().join(format!("zori-trk-par-{}", now_secs()));
    let (tr, em, log) = sleeper_fixture(&dir, &["a", "b"], None).await;
    tr.run_all(&em).await;

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Done);
    assert_eq!(s.nodes["b"].status, TaskStatus::Done);

    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "two starts + two ends, got {lines:?}");
    assert!(lines[0].starts_with("start-"), "{lines:?}");
    assert!(lines[1].starts_with("start-"), "{lines:?}");
    assert!(lines[2].starts_with("end-"), "{lines:?}");
    assert!(lines[3].starts_with("end-"), "{lines:?}");
    let mut starts: Vec<&str> = lines
        .iter()
        .take(2)
        .map(|l| l.trim_start_matches("start-"))
        .collect();
    starts.sort_unstable();
    assert_eq!(starts, vec!["a", "b"], "{lines:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `max_parallel: 1` serializes the level: every `end-<tag>` immediately
/// follows its own `start-<tag>` — the cap is honoured, not advisory.
#[tokio::test]
async fn run_all_respects_max_parallel_one() {
    let dir = std::env::temp_dir().join(format!("zori-trk-cap-{}", now_secs()));
    let (tr, em, log) = sleeper_fixture(&dir, &["a", "b"], Some(1)).await;
    tr.run_all(&em).await;

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Done);
    assert_eq!(s.nodes["b"].status, TaskStatus::Done);

    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "two starts + two ends, got {lines:?}");
    assert!(
        lines[0].starts_with("start-") && lines[1].starts_with("end-"),
        "{lines:?}"
    );
    assert!(
        lines[2].starts_with("start-") && lines[3].starts_with("end-"),
        "{lines:?}"
    );
    assert_eq!(
        lines[0].trim_start_matches("start-"),
        lines[1].trim_start_matches("end-"),
        "first end must belong to the first start, got {lines:?}"
    );
    assert_eq!(
        lines[2].trim_start_matches("start-"),
        lines[3].trim_start_matches("end-"),
        "second end must belong to the second start, got {lines:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn steer_updates_output_and_marks_downstream_stale() {
    let dir = std::env::temp_dir().join(format!("zori-trk-steer-{}", now_secs()));
    let (tr, em) = tracked_fixture(&dir).await;
    tr.run_all(&em).await;

    tr.steer(&em, "a", "actually use the word ZEBRA", None)
        .await
        .unwrap();

    let s = em.snapshot();
    // a gained [human, agent] turns and its output is the steer reply.
    assert_eq!(s.nodes["a"].turns.len(), 3);
    assert_eq!(s.nodes["a"].turns[1].role, Role::Human);
    assert_eq!(s.nodes["a"].turns[2].text, "actually use the word ZEBRA");
    assert_eq!(s.nodes["a"].output, "actually use the word ZEBRA");
    assert_eq!(s.nodes["a"].status, TaskStatus::Done);
    // b depended on a's output → now Stale, awaiting re-run.
    assert_eq!(s.nodes["b"].status, TaskStatus::Stale);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_stale_refreshes_downstream_from_new_output() {
    let dir = std::env::temp_dir().join(format!("zori-trk-rerun-{}", now_secs()));
    let (tr, em) = tracked_fixture(&dir).await;
    tr.run_all(&em).await;
    tr.steer(&em, "a", "REVISED", None).await.unwrap();
    assert_eq!(em.snapshot().nodes["b"].status, TaskStatus::Stale);

    tr.rerun_stale(&em).await;

    let s = em.snapshot();
    assert_eq!(s.nodes["b"].status, TaskStatus::Done);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_picks_up_operator_override() {
    // The console's fix-and-rerun loop: a task registered via
    // override_task must be what the next rerun executes — not the
    // boot-time spec. This is the "typo'd model, node failed, fixed it in
    // Config" path; modelled here on the prompt, which echo echoes back.
    let dir = std::env::temp_dir().join(format!("zori-trk-ovr-{}", now_secs()));
    let (tr, em) = tracked_fixture(&dir).await;
    tr.run_all(&em).await;
    assert_eq!(em.snapshot().nodes["a"].output, "say a");

    // Mark the node Failed, as a dead attempt would be.
    em.mutate(|st| {
        let n = st.nodes.get_mut("a").unwrap();
        n.status = TaskStatus::Failed;
        n.output.clear();
    })
    .unwrap();

    // The operator's fix: same id/deps, corrected prompt.
    let mut fixed = tr.task("a").unwrap();
    fixed.in_field = "CORRECTED PROMPT".into();
    tr.override_task(fixed);
    tr.rerun(&em, "a").await.unwrap();

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Done);
    assert_eq!(s.nodes["a"].output, "CORRECTED PROMPT");
    // The effective flow (what gets persisted) carries the fix too.
    let eff = tr.effective_flow();
    let a = eff.tasks.iter().find(|t| t.id == "a").unwrap();
    assert_eq!(a.in_field, "CORRECTED PROMPT");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_driver_error_marks_node_failed_not_running() {
    // Regression: a rerun whose exec driver-errors (bad command) used to
    // leave the node zombie-Running — the claim had flipped it and the Err
    // path never recorded anything, so the node could never be re-run.
    let dir = std::env::temp_dir().join(format!("zori-trk-rerr-{}", now_secs()));
    let flow: Flow = serde_yaml::from_str(
        "name: zomb\ndefault_timeout_secs: 10\nharnesses:\n  dead:\n    command: [/nonexistent/broken-cmd]\ntasks:\n  - id: a\n    harness: dead\n    workspace: task\n    in: hi\n",
    )
    .unwrap();
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(
        flow,
        plan.clone(),
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "zomb-1".into(),
        "zomb".into(),
        "z.yml".into(),
        Some(dir.join("run")),
        plan.levels.clone(),
        &[("a".into(), "dead".into(), None, false, vec![])],
    );
    let em = Emitter::new(state);
    tr.run_all(&em).await;
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Failed);

    // Now the rerun: must fail again (command still broken) but the node
    // must land Failed — not Running.
    let _ = tr.rerun(&em, "a").await;
    let n = &em.snapshot().nodes["a"];
    assert_eq!(n.status, TaskStatus::Failed, "zombie Running is the bug");
    assert!(n.stderr.contains("driver error"), "stderr: {}", n.stderr);
    assert!(
        n.attempts.is_empty(),
        "failed spawn cannot start an execution span"
    );
    let manifest = tr.art.manifest.snapshot();
    assert_eq!(manifest.tasks["a"].attempts.len(), 2);
    for (nonce, record) in &manifest.tasks["a"].attempts {
        assert_eq!(record.started_at, None);
        assert_eq!(record.details.verdict.as_deref(), Some("driver-error"));
        let path = tr.art.dirs.attempt_dir("a", nonce).join("meta.json");
        let meta: AttemptMeta = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(meta.started_at, None);
        assert!(meta.details.process.is_none());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_refuses_unfinished_deps_before_wiping_the_node() {
    // Review M4: `rerun` is reachable without the console's claim gate
    // (rerun_stale, future callers), so its own dependency check must run
    // BEFORE reset_node — the old order destroyed the session and the
    // captured output first and only then died on the dep error.
    let dir = std::env::temp_dir().join(format!("zori-trk-rdep-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "rdep".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &["a"])],
        failover: None,
    };
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "rdep-1".into(),
        "rdep".into(),
        "r.yml".into(),
        Some(dir.join("run")),
        plan.levels.clone(),
        &[
            ("a".into(), "echo".into(), None, false, vec![]),
            ("b".into(), "echo".into(), None, false, vec!["a".into()]),
        ],
    );
    let em = Emitter::new(state);
    // a died, b was skipped under it — the exact shape the bug accepted.
    em.mutate(|s| {
        s.nodes.get_mut("a").unwrap().status = TaskStatus::Failed;
        let b = s.nodes.get_mut("b").unwrap();
        b.status = TaskStatus::Skipped;
        b.output = "precious earlier transcript".into();
    })
    .unwrap();
    let e = tr.rerun(&em, "b").await.unwrap_err();
    assert!(
        e.to_string().contains("unfinished dependencies: a"),
        "{e:#}"
    );
    let b = &em.snapshot().nodes["b"];
    assert_eq!(
        b.status,
        TaskStatus::Skipped,
        "refused rerun must not touch the node"
    );
    assert_eq!(
        b.output, "precious earlier transcript",
        "output must survive the refusal"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_stale_holds_back_nodes_with_unfinished_deps() {
    // Review M4: the stale sweep must skip a Stale node whose producer is
    // not Done *now* (e.g. the producer's own rerun in an earlier level
    // failed again) — and say so on the node, instead of silently running
    // it with a broken prompt or silently doing nothing.
    let dir = std::env::temp_dir().join(format!("zori-trk-sdep-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "sdep".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &["a"])],
        failover: None,
    };
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "sdep-1".into(),
        "sdep".into(),
        "s.yml".into(),
        Some(dir.join("run")),
        plan.levels.clone(),
        &[
            ("a".into(), "echo".into(), None, false, vec![]),
            ("b".into(), "echo".into(), None, false, vec!["a".into()]),
        ],
    );
    let em = Emitter::new(state);
    em.mutate(|s| {
        s.nodes.get_mut("a").unwrap().status = TaskStatus::Failed;
        s.nodes.get_mut("b").unwrap().status = TaskStatus::Stale;
    })
    .unwrap();
    tr.rerun_stale(&em).await;
    let s = em.snapshot();
    assert_eq!(s.nodes["b"].status, TaskStatus::Stale, "held back, not run");
    assert!(
        s.nodes["b"].stderr.contains("rerun-stale held back"),
        "the skip must be explained: {}",
        s.nodes["b"].stderr
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn optional_failed_dep_does_not_block_join() {
    // a(optional) fails via a bad harness? echo never fails, so model it by
    // pre-marking a as Failed and checking b still runs.
    let dir = std::env::temp_dir().join(format!("zori-trk-opt-{}", now_secs()));
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "opt".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![
            {
                let mut t = echo_task("a", &[]);
                t.optional = true;
                t
            },
            echo_task("b", &["a"]),
        ],
        failover: None,
    };
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "opt-1".into(),
        "opt".into(),
        "o.yml".into(),
        Some(dir.join("run")),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    let em = Emitter::new(state);
    // Pretend the optional branch died before b's level.
    em.set_status("a", TaskStatus::Failed);
    // b must not be blocked (optional dep), and its prompt resolves the gap.
    assert!(!tr.blocked(&em, &flow.tasks[1]));
    // Review (minor): the untested half was what the JOIN actually SEES of
    // the dead branch. `blocked` only says "not blocking"; the real risk
    // was the join rendering either the branch's stale output or a hard
    // "unknown reference" error. `outputs_snapshot` is the production
    // function that substitutes an honest gap — pin it: a Failed optional
    // maps to the `missing_output` placeholder, not its output and not a
    // missing key.
    let outs = tr.outputs_snapshot(&em);
    assert_eq!(
        outs.get("a"),
        Some(&missing_output("a")),
        "the join receives an honest gap for the failed optional branch"
    );
    assert!(
        outs.get("a")
            .is_some_and(|t| t.contains("did not complete")),
        "the placeholder is explicit that the branch produced nothing"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- proposal gate: the propose→validate→(fix) loop for chat nodes -----
//
// `proposal_gate` runs on a chat node's FINAL turn: a ```zori-flow block
// becomes a server-checked FlowProposal. A valid graph is parked for the
// operator's Run click; an invalid one earns a bounded repair turn. These
// drive the gate directly with a controlled node so the verdict is asserted
// without depending on an echo round-trip (the echo wiring is exercised by
// the existing supervision tests).

/// A chat-shaped single-node TrackedRun: node "chat" is resumable (Echo) and
/// `is_chat` is on, so `proposal_gate` engages.
async fn chat_gate_fixture(dir: &std::path::Path) -> (TrackedRun, Emitter, Task) {
    let task = Task {
        id: "chat".into(),
        ..echo_task("chat", &[])
    };
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "chat".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(20),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![task.clone()],
        failover: None,
    };
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "chat-1".into(),
        flow.name.clone(),
        "chat.yml".into(),
        Some(dir.join("run")),
        plan.levels.clone(),
        &[("chat".into(), "echo".into(), None, false, vec![])],
    );
    let em = Emitter::new(state);
    em.mutate(|st| st.is_chat = true).unwrap();
    (tr, em, task)
}

/// Commit a fake agent reply (and a resumable session) onto the chat node.
fn set_chat_reply(em: &Emitter, output: &str) {
    em.mutate(|st| {
        let n = st.nodes.get_mut("chat").expect("chat node");
        n.output = output.to_string();
        n.turns.push(crate::state::Turn {
            role: Role::Agent,
            text: output.to_string(),
            ts: now_secs(),
        });
        n.session = Some(SessionRef::Echo);
    })
    .unwrap();
}

const VALID_GRAPH: &str =
    "here is the agreed graph:\n```zori-flow\nname: ok\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n```";
const VALID_GRAPH_V2: &str =
    "```zori-flow\nname: ok\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n  - id: b\n    harness: echo\n    in: yo\n    depends_on: [a]\n```";
const BAD_GRAPH: &str =
    "```zori-flow\nname: bad\ntasks:\n  - id: a\n    harness: nosuch-harness\n    in: hi\n```";

#[tokio::test]
async fn gate_first_proposal_base_is_the_board_shipped_with_the_turn() {
    let dir = std::env::temp_dir().join(format!("zori-gate-base1-{}", now_secs()));
    let (tr, em, task) = chat_gate_fixture(&dir).await;
    // The operator shipped a board with the turn (a steer carries `graph`);
    // the runner parks it in `canvas` for exactly this moment.
    let shipped = serde_json::json!({
        "name": "shipped", "tasks": [
            { "id": "pre", "harness": "echo", "in": "op-edited" }
        ]
    });
    *tr.canvas.lock().unwrap() = Some(shipped.clone());
    set_chat_reply(&em, VALID_GRAPH);
    tr.proposal_gate(&em, &task).await;
    let p = em.snapshot().nodes["chat"]
        .proposal
        .clone()
        .expect("proposal stored");
    assert_eq!(
        p.base.as_ref(),
        Some(&shipped),
        "a first proposal merges against the board shipped with the turn"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gate_later_proposal_base_is_the_prior_accepted_graph() {
    let dir = std::env::temp_dir().join(format!("zori-gate-base2-{}", now_secs()));
    let (tr, em, task) = chat_gate_fixture(&dir).await;
    // Turn 1: a valid proposal is accepted (its spec becomes the agent's view).
    set_chat_reply(&em, VALID_GRAPH);
    tr.proposal_gate(&em, &task).await;
    let first = em.snapshot().nodes["chat"]
        .proposal
        .clone()
        .expect("first proposal");
    assert!(first.base.is_none(), "no canvas shipped with this turn");

    // Turn 2 ships a NEWER board (the operator edited before sending), but
    // the merge base must stay the agent's last accepted graph: an edit
    // made before sending is operator-owned and a reply echoing the
    // pre-edit value must not be able to revert it.
    let shipped = serde_json::json!({
        "name": "shipped", "tasks": [
            { "id": "a", "harness": "echo", "in": "OPERATOR-EDIT" }
        ]
    });
    *tr.canvas.lock().unwrap() = Some(shipped);
    set_chat_reply(&em, VALID_GRAPH_V2);
    tr.proposal_gate(&em, &task).await;
    let second = em.snapshot().nodes["chat"]
        .proposal
        .clone()
        .expect("second proposal");
    assert_eq!(second.turn, Some(1));
    assert_eq!(
        second.base.as_ref(),
        first.spec.as_ref(),
        "the second proposal merges against the first proposal's spec, not the shipped board"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gate_stores_valid_proposal_and_parks_it() {
    let dir = std::env::temp_dir().join(format!("zori-gate-ok-{}", now_secs()));
    let (tr, em, task) = chat_gate_fixture(&dir).await;
    set_chat_reply(&em, VALID_GRAPH);
    let fix = tr.proposal_gate(&em, &task).await;
    assert!(
        fix.is_none(),
        "a valid graph parks, it earns no repair turn"
    );
    let s = em.snapshot();
    let p = s.nodes["chat"].proposal.clone().expect("proposal stored");
    assert!(p.valid);
    assert_eq!(p.status, ProposalStatus::Proposed);
    assert!(p.errors.is_empty());
    assert!(
        p.levels.iter().flatten().any(|id| id == "a"),
        "levels sketched"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gate_asks_to_repair_an_invalid_proposal_once() {
    let dir = std::env::temp_dir().join(format!("zori-gate-fix-{}", now_secs()));
    let (tr, em, task) = chat_gate_fixture(&dir).await;
    set_chat_reply(&em, BAD_GRAPH);
    let fix = tr.proposal_gate(&em, &task).await;
    assert!(fix.is_some(), "an invalid graph earns a repair turn");
    let Some(ExecMode::Resume(sess, text)) = fix else {
        panic!("the repair turn must resume the same session");
    };
    assert!(matches!(sess, SessionRef::Echo), "same session continues");
    assert!(
        text.contains(crate::proposal::FENCE_TAG),
        "repair text names the fence"
    );
    let s = em.snapshot();
    let p = s.nodes["chat"].proposal.clone().unwrap();
    assert!(!p.valid);
    assert_eq!(p.fix_rounds, 1, "the first repair is counted");
    assert_eq!(
        p.turn,
        Some(0),
        "the card belongs to the agent, not the repair note"
    );
    assert!(p.spec.is_none());
    assert_eq!(p.preview.as_ref().unwrap()[0].harness, "nosuch-harness");
    assert!(!p.errors.is_empty(), "the failures are reported");
    assert!(
        s.nodes["chat"]
            .turns
            .iter()
            .any(|t| t.role == Role::System && t.text.contains("failed validation")),
        "a system turn announces the repair"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gate_stops_repairing_once_the_budget_is_spent() {
    let dir = std::env::temp_dir().join(format!("zori-gate-cap-{}", now_secs()));
    let (tr, em, task) = chat_gate_fixture(&dir).await;
    set_chat_reply(&em, BAD_GRAPH);
    // Pretend the bounded budget is already spent.
    em.mutate(|st| {
        st.nodes.get_mut("chat").unwrap().proposal = Some(FlowProposal {
            raw: String::new(),
            hash: String::new(),
            valid: false,
            errors: vec!["x".into()],
            warnings: vec![],
            levels: vec![],
            spec: None,
            preview: None,
            turn: None,
            base: None,
            placed_at: None,
            fix_rounds: crate::proposal::MAX_FIX_ROUNDS,
            status: ProposalStatus::Proposed,
            run_id: None,
            ts: 0,
        });
    })
    .unwrap();
    let fix = tr.proposal_gate(&em, &task).await;
    assert!(fix.is_none(), "budget exhausted → no further repair turn");
    let s = em.snapshot();
    assert_eq!(
        s.nodes["chat"].proposal.as_ref().unwrap().fix_rounds,
        crate::proposal::MAX_FIX_ROUNDS,
        "the count does not run past the budget"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gate_ignores_a_reply_without_a_block() {
    let dir = std::env::temp_dir().join(format!("zori-gate-none-{}", now_secs()));
    let (tr, em, task) = chat_gate_fixture(&dir).await;
    set_chat_reply(&em, "let's discuss the plan first: step 1, then step 2");
    let fix = tr.proposal_gate(&em, &task).await;
    assert!(
        fix.is_none(),
        "a plain conversational turn is not a proposal"
    );
    let s = em.snapshot();
    assert!(
        s.nodes["chat"].proposal.is_none(),
        "no block leaves no proposal"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn gate_is_a_noop_for_non_chat_runs() {
    let dir = std::env::temp_dir().join(format!("zori-gate-nonchat-{}", now_secs()));
    let (tr, em, task) = chat_gate_fixture(&dir).await;
    em.mutate(|st| st.is_chat = false).unwrap();
    set_chat_reply(&em, VALID_GRAPH);
    let fix = tr.proposal_gate(&em, &task).await;
    assert!(fix.is_none());
    let s = em.snapshot();
    assert!(
        s.nodes["chat"].proposal.is_none(),
        "an ordinary flow is never gated"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The operator's run-stop (D12): an in-flight child group is killed and its
/// node settles `Stopped`; nodes the scheduler had not reached settle
/// `Stopped` too — not `Skipped` (a skip is dep-driven; this is the
/// operator's call). The run itself reports `Stopped`, not `Failed`.
#[tokio::test]
async fn stop_run_kills_in_flight_and_settles_pending_stopped() {
    let dir = std::env::temp_dir().join(format!("zori-stop-run-{}", now_secs()));
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "sleeper".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "echo half; sleep 60".to_string(),
            ]),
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
        watchdog: Some(crate::config::Watchdog {
            retry: Some(0),
            nudges: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "stop-run".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(60),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![
            Task {
                harness: "sleeper".into(),
                in_field: "go".into(),
                ..echo_task("a", &[])
            },
            Task {
                harness: "sleeper".into(),
                in_field: "go".into(),
                ..echo_task("b", &["a"])
            },
        ],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let drive = {
        let (tr, em) = (tr.clone(), em.clone());
        tokio::spawn(async move { tr.run_all(&em).await })
    };
    // Wait for node a to actually be in-flight, then stop the run.
    for _ in 0..100 {
        if em.snapshot().nodes["a"].status == TaskStatus::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        em.snapshot().nodes["a"].status,
        TaskStatus::Running,
        "a must be in-flight before the stop"
    );
    tr.stop_run();
    tokio::time::timeout(Duration::from_secs(20), drive)
        .await
        .expect("run_all returns promptly after the kill")
        .expect("run_all joins");

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Stopped);
    assert!(
        s.nodes["a"].stderr.starts_with("stopped by operator"),
        "{:?}",
        s.nodes["a"].stderr
    );
    assert!(s.nodes["a"].finished_at.is_some());
    assert_eq!(
        s.nodes["b"].status,
        TaskStatus::Stopped,
        "a pending node settles stopped, not skipped"
    );
    assert_eq!(s.status, crate::state::RunStatus::Stopped);

    // The killed attempt kept its artifacts; the pending node recorded why
    // it never ran.
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let a = &manifest.tasks["a"].attempts["r0"];
    assert_eq!(a.status, "stopped");
    let b = &manifest.tasks["b"].attempts["stopped"];
    assert_eq!(b.status, "stopped");

    // A stop belongs to the attempt it interrupted: the flag was retired on
    // the way out, so a rerun is admitted cleanly.
    let epoch = tr.epoch();
    assert!(
        tr.admit("a", epoch).is_some(),
        "a stopped node admits a rerun"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn shutdown_during_pipe_drain_kills_descendant_and_keeps_leader_verdict() {
    fn running(pid: &str) -> bool {
        let ps = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", pid])
            .output()
            .unwrap();
        let stat = String::from_utf8(ps.stdout).unwrap();
        !stat.trim().is_empty() && !stat.trim().starts_with('Z')
    }
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-drain"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: drain
harnesses:
  fork:
    command: [sh, -c, 'trap "" TERM; sleep 45 & echo "$$ $!" > pids; echo complete; exit 0']
tasks:
  - {id: work, harness: fork, in: go}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = {
        let (tr, em) = (tr.clone(), em.clone());
        tokio::spawn(async move { tr.run_all(&em).await })
    };
    let descendant = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(pids) = std::fs::read_to_string(dir.join("run/tasks/work/work/pids")) {
                if let Some((leader, sleeper)) = pids.trim().split_once(' ') {
                    if !running(leader) && running(sleeper) {
                        break sleeper.to_owned();
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("leader exited while a descendant still owns its pipes");
    tr.shutdown();
    tokio::time::timeout(Duration::from_secs(6), worker)
        .await
        .unwrap()
        .unwrap();
    assert!(!running(&descendant), "descendant survived shutdown");
    let state = em.snapshot();
    assert_eq!(state.nodes["work"].status, TaskStatus::Done);
    assert_eq!(state.nodes["work"].exit_code, Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn protocol_failure_retires_the_group_before_fresh_retry() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failed-protocol-group"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: failed-protocol-group
watchdog: {retry: 1, nudges: 0}
harnesses:
  codex:
    command:
      - sh
      - -c
      - |
        if test -f helper.pid; then
          ps -o stat= -p "$(cat helper.pid)" > retry-observed || :
          echo '{"type":"item.completed","item":{"type":"agent_message","text":"Retry complete."}}'
          echo '{"type":"turn.completed"}'
        else
          sleep 15 </dev/null >/dev/null 2>&1 &
          echo $! > helper.pid
          echo '{"type":"turn.failed","error":{"message":"task failed"}}'
        fi
        exit 0
tasks:
  - {id: work, harness: codex, in: go}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let observed = std::fs::read_to_string(dir.join("run/tasks/work/work/retry-observed")).unwrap();
    assert!(
        observed.trim().is_empty() || observed.trim().starts_with('Z'),
        "fresh retry overlapped a helper from the failed attempt: {observed}"
    );
    assert_eq!(em.snapshot().nodes["work"].status, TaskStatus::Done);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Supervisor shutdown uses the same process-group kill path as an operator
/// stop, but it is not a failed attempt and it must not consume a watchdog
/// retry. It is also terminal for this in-memory driver: once shutdown starts,
/// no later admission may spawn more work.
#[tokio::test]
async fn shutdown_kills_in_flight_without_retry_or_failure_accounting() {
    let dir = std::env::temp_dir().join(format!("zori-shutdown-run-{}", now_secs()));
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "sleeper".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "sleep 60".to_string(),
            ]),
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
        watchdog: Some(crate::config::Watchdog {
            retry: Some(2),
            nudges: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "shutdown-run".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(60),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![
            Task {
                harness: "sleeper".into(),
                in_field: "go".into(),
                ..echo_task("a", &[])
            },
            Task {
                harness: "sleeper".into(),
                in_field: "go".into(),
                ..echo_task("b", &["a"])
            },
        ],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let drive = {
        let (tr, em) = (tr.clone(), em.clone());
        tokio::spawn(async move { tr.run_all(&em).await })
    };
    for _ in 0..100 {
        if em.snapshot().nodes["a"].status == TaskStatus::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Running);

    // A command admitted before the signal can still be rendering its
    // prompt. It must never reach the OS spawn after shutdown has returned.
    let preparing = tr.admit("preparing", tr.epoch()).unwrap();
    tr.shutdown();
    assert!(preparing
        .spawn(&mut Command::new(dir.join("must-never-execute")))
        .unwrap()
        .is_none());
    tokio::time::timeout(Duration::from_secs(20), drive)
        .await
        .expect("run_all returns promptly after shutdown")
        .expect("run_all joins");

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Stopped);
    assert!(
        s.nodes["a"]
            .stderr
            .starts_with("interrupted by zori shutdown"),
        "{:?}",
        s.nodes["a"].stderr
    );
    assert_eq!(s.nodes["b"].status, TaskStatus::Stopped);
    assert!(
        s.nodes["b"].stderr.contains("interrupted by zori shutdown"),
        "{:?}",
        s.nodes["b"].stderr
    );
    assert_eq!(s.status, crate::state::RunStatus::Stopped);

    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let attempts = &manifest.tasks["a"].attempts;
    assert_eq!(
        attempts.len(),
        1,
        "shutdown must not spawn retry r1: {attempts:?}"
    );
    assert_eq!(attempts["r0"].status, "stopped");
    assert!(
        attempts["r0"]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("interrupted by zori shutdown")),
        "{:?}",
        attempts["r0"].error
    );
    assert!(
        tr.admit("a", tr.epoch()).is_none(),
        "shutdown is terminal for this in-memory driver"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A supervisor shutdown can land in the narrow window between admission and
/// the OS spawn itself. The spawn gate then refuses the prepared command:
/// no child ever ran, so no execution span exists to close and the attempt
/// is accounted like a pre-execution stop instead of panicking on the
/// missing span.
#[cfg(unix)]
#[tokio::test]
async fn shutdown_after_admission_before_spawn_settles_stopped() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-spawn-gate"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: spawn-gate
harnesses:
  never:
    command: [sh, -c, 'echo must-not-run']
tasks:
  - {id: work, harness: never, in: go}
"#,
    )
    .unwrap();
    let (mut tr, em) = supervised_fixture(&dir, flow).await;
    let gate = tr.clone();
    tr.pre_spawn_probe = Some(Arc::new(move |_| gate.shutdown()));
    tr.run_all(&em).await;

    let s = em.snapshot();
    let n = &s.nodes["work"];
    assert_eq!(n.status, TaskStatus::Stopped);
    assert!(
        n.stderr.starts_with("interrupted by zori shutdown"),
        "{:?}",
        n.stderr
    );
    assert!(
        n.attempts.is_empty(),
        "no execution span without a spawned child"
    );
    assert!(n.finished_at.is_some());
    assert_eq!(s.status, crate::state::RunStatus::Stopped);

    // One honest "stopped" manifest record — no retry, no child exit. The
    // prepared attempt dir keeps only its orphaned prompt.txt.
    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let attempts = &manifest.tasks["work"].attempts;
    assert_eq!(attempts.len(), 1, "{attempts:?}");
    let stopped = &attempts["stopped"];
    assert_eq!(stopped.status, "stopped");
    assert_eq!(
        stopped.error.as_deref(),
        Some("interrupted by zori shutdown before the attempt started")
    );
    assert!(stopped.started_at.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

/// A single-node stop kills just that attempt: its dependents settle
/// `Skipped` (their input never completed — the dep rule, not the stop),
/// while untouched nodes run on.
#[tokio::test]
async fn stop_node_settles_node_and_skips_dependents() {
    let dir = std::env::temp_dir().join(format!("zori-stop-node-{}", now_secs()));
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "sleeper".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "sh".to_string(),
                "-c".to_string(),
                "sleep 60".to_string(),
            ]),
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
        watchdog: Some(crate::config::Watchdog {
            retry: Some(0),
            nudges: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "stop-node".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(60),
        permission_mode: None,
        max_parallel: None,
        tasks: vec![
            Task {
                harness: "sleeper".into(),
                in_field: "go".into(),
                ..echo_task("a", &[])
            },
            echo_task("b", &["a"]),
            echo_task("c", &[]),
        ],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let drive = {
        let (tr, em) = (tr.clone(), em.clone());
        tokio::spawn(async move { tr.run_all(&em).await })
    };
    for _ in 0..100 {
        if em.snapshot().nodes["a"].status == TaskStatus::Running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tr.stop_node("a");
    tokio::time::timeout(Duration::from_secs(20), drive)
        .await
        .expect("run_all returns promptly after the kill")
        .expect("run_all joins");

    let s = em.snapshot();
    assert_eq!(s.nodes["a"].status, TaskStatus::Stopped);
    assert_eq!(
        s.nodes["b"].status,
        TaskStatus::Skipped,
        "b's required input never completed"
    );
    assert_eq!(
        s.nodes["c"].status,
        TaskStatus::Done,
        "untouched sibling runs on"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Write a fake compare harness. It emits a block with one unanchored quote on
/// the first run; after zori's fix instruction is visible in the reconstructed
/// transcript it emits either the corrected block or the same bad block again.
fn compare_harness_script(dir: &std::path::Path, correct_on_fix: bool) -> PathBuf {
    let second = if correct_on_fix {
        r#"{"version":1,"sources":["a","b"],"ideas":[{"id":"i1","kind":"shared","title":"Shared fact","quotes":{"a":"say a","b":"say b"}}]}"#
    } else {
        r#"{"version":1,"sources":["a","b"],"ideas":[{"id":"i1","kind":"shared","title":"Shared fact","quotes":{"a":"alpha missing","b":"say b"}}]}"#
    };
    let script = format!(
        r#"#!/bin/sh
if grep -q 'compare block needs a fix' "$2"; then
cat <<'REPLY'
```zori-compare
{second}
```
REPLY
else
cat <<'REPLY'
first analysis

```zori-compare
{{"version":1,"sources":["a","b"],"ideas":[{{"id":"i1","kind":"shared","title":"Shared fact","quotes":{{"a":"alpha missing","b":"say b"}}}}]}}
```
REPLY
fi
"#,
    );
    let path = dir.join("comparecli.sh");
    std::fs::write(&path, script).unwrap();
    path
}

async fn compare_gate_fixture(
    dir: &std::path::Path,
    correct_on_fix: bool,
) -> (TrackedRun, Emitter) {
    std::fs::create_dir_all(dir).unwrap();
    let script = compare_harness_script(dir, correct_on_fix);
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "comparecli".to_string(),
        crate::config::HarnessOverride {
            transcript_chat: Some(true),
            command: Some(vec!["sh".into(), script.display().to_string()]),
            prompt_via: Some(PromptVia::File),
            prompt_file_flag: Some("--prompt-file".into()),
            ..Default::default()
        },
    );
    let mut compare = echo_task("compare", &["a", "b"]);
    compare.harness = "comparecli".into();
    compare.in_field = "compare these".into();
    compare.view = Some("compare".into());
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: Some(crate::config::Watchdog {
            retry: Some(0),
            nudges: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "compare-gate".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &[]), compare],
        failover: None,
    };
    supervised_fixture(dir, flow).await
}

#[tokio::test]
async fn compare_gate_nudges_unanchored_quotes_and_accepts_the_correction() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("compare-gate-ok"));
    let (tr, em) = compare_gate_fixture(&dir, true).await;
    tr.run_all(&em).await;
    let state = em.snapshot();
    let node = &state.nodes["compare"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    let mark = node.compare.as_ref().expect("compare mark recorded");
    assert_eq!(mark.fix_rounds, 1);
    assert_eq!(mark.unanchored, 0);
    assert_eq!(mark.state, "ok");
    assert!(
        node.turns.iter().any(|t| t.role == Role::System
            && t.text.contains("compare block needs fixing")
            && t.text.contains("round 1/2")),
        "system fix note recorded: {:?}",
        node.turns
    );
    let attempt_dirs: Vec<_> = std::fs::read_dir(dir.join("run/tasks/compare"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with('t'))
        .collect();
    assert_eq!(attempt_dirs.len(), 1, "one same-session resume attempt");
    let report = crate::compare::build_report(
        "sup-1",
        "compare",
        &tr.task("compare").unwrap(),
        &state,
        1_800_000_000,
    )
    .unwrap();
    assert_eq!(report.state, crate::compare::CompareState::Ok);
    assert_eq!(report.unanchored, 0);
    assert_eq!(
        report.analysis, "first analysis",
        "the block-only fix reply preserves the earlier prose"
    );
    assert_eq!(report.ideas.len(), 1);
    assert!(report.ideas[0]
        .quotes
        .iter()
        .all(|q| q.match_kind == crate::compare::AnchorMatch::Exact));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn compare_gate_exhausts_two_fix_rounds_and_still_settles_done() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("compare-gate-exhausted"));
    let (tr, em) = compare_gate_fixture(&dir, false).await;
    tr.run_all(&em).await;
    let state = em.snapshot();
    let node = &state.nodes["compare"];
    assert_eq!(
        node.status,
        TaskStatus::Done,
        "a bad block never fails the node"
    );
    let mark = node.compare.as_ref().expect("compare mark recorded");
    assert_eq!(mark.fix_rounds, crate::compare::MAX_COMPARE_FIXES);
    assert_eq!(mark.unanchored, 1);
    assert_eq!(mark.state, "partial");
    let rounds = node
        .turns
        .iter()
        .filter(|t| t.role == Role::System && t.text.contains("compare block needs fixing"))
        .count();
    assert_eq!(rounds, 2, "exactly the bounded two fix requests");
    let report = crate::compare::build_report(
        "sup-1",
        "compare",
        &tr.task("compare").unwrap(),
        &state,
        1_800_000_000,
    )
    .unwrap();
    assert_eq!(report.state, crate::compare::CompareState::Partial);
    assert_eq!(report.unanchored, 1);
    assert_eq!(report.fixes.sent, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_of_a_compare_node_resets_the_fix_budget_and_transcript() {
    // A from-scratch rerun opens a NEW session, so the compare gate must start
    // its fix loop over: the prior attempt's transcript and its exhausted
    // `compare` mark can neither let build_report scan a stale block nor pin
    // `prior_fix` at the cap (which would give the new attempt's first bad
    // block no nudge at all).
    let dir = std::env::temp_dir().join(artifacts::new_run_id("compare-gate-rerun"));
    let (tr, em) = compare_gate_fixture(&dir, false).await;
    tr.run_all(&em).await;
    let before = em.snapshot();
    let first = &before.nodes["compare"];
    assert_eq!(
        first.compare.as_ref().unwrap().fix_rounds,
        crate::compare::MAX_COMPARE_FIXES
    );
    // One initial reply plus two fix resumes, each a fresh agent turn.
    assert_eq!(
        first.turns.iter().filter(|t| t.role == Role::Agent).count(),
        3,
        "the exhausted first run records three agent turns"
    );

    tr.rerun(&em, "compare").await.unwrap();

    let state = em.snapshot();
    let node = &state.nodes["compare"];
    assert_eq!(node.status, TaskStatus::Done);
    // The rerun is a fresh attempt that emitted a bad block, so the gate
    // climbs the budget again from zero — three agent turns re-recorded from
    // scratch, not the prior transcript with one un-nudged turn appended.
    assert_eq!(
        node.turns.iter().filter(|t| t.role == Role::Agent).count(),
        3,
        "the rerun re-records its own transcript instead of appending to the stale one"
    );
    let mark = node.compare.as_ref().expect("compare mark recorded");
    assert_eq!(mark.fix_rounds, crate::compare::MAX_COMPARE_FIXES);
    assert_eq!(mark.state, "partial");
    let rounds = node
        .turns
        .iter()
        .filter(|t| t.role == Role::System && t.text.contains("compare block needs fixing"))
        .count();
    assert_eq!(
        rounds, 2,
        "the fresh attempt gets its own bounded two fix requests"
    );
    let report = crate::compare::build_report(
        "sup-1",
        "compare",
        &tr.task("compare").unwrap(),
        &state,
        1_800_000_000,
    )
    .unwrap();
    assert_eq!(report.state, crate::compare::CompareState::Partial);
    assert_eq!(report.fixes.sent, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn watchdog_retry_after_compare_transcript_reset_uses_the_new_turn_baseline() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("compare-retry-turn-reset"));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("failcli.sh");
    std::fs::write(
        &script,
        "#!/bin/sh
cat >/dev/null
printf 'failing compare attempt\n'
exit 1
",
    )
    .unwrap();
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "failcli".to_string(),
        crate::config::HarnessOverride {
            command: Some(vec!["sh".into(), script.display().to_string()]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    let mut compare = echo_task("compare", &["a", "b"]);
    compare.harness = "failcli".into();
    compare.in_field = "compare these".into();
    compare.view = Some("compare".into());
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: Some(crate::config::Watchdog {
            retry: Some(1),
            nudges: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "compare-retry-reset".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &[]), compare],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.launch(&em, "a").await;
    tr.launch(&em, "b").await;
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Done);
    assert_eq!(em.snapshot().nodes["b"].status, TaskStatus::Done);

    // A manual rerun of compare deliberately keeps the operator-visible
    // transcript until reset_node. Make that pre-reset history longer than the
    // short failed retry history: the watchdog must rebase its operator-input
    // slice after the compare reset instead of indexing by the old length.
    em.mutate(|st| {
        let n = st.nodes.get_mut("compare").unwrap();
        n.status = TaskStatus::Done;
        n.output = "prior compare report".into();
        for i in 0..8 {
            n.turns.push(crate::state::Turn {
                role: Role::Agent,
                text: format!("prior turn {i}"),
                ts: now_secs(),
            });
        }
    })
    .unwrap();

    tr.rerun(&em, "compare").await.unwrap();
    let node = &em.snapshot().nodes["compare"];
    assert_eq!(
        node.status,
        TaskStatus::Failed,
        "the bounded retry settles failed instead of panicking: {}",
        node.stderr
    );
    let attempts = &tr.art.manifest.snapshot().tasks["compare"].attempts;
    assert!(
        attempts.contains_key("r0") && attempts.contains_key("r1"),
        "the watchdog really spent its retry instead of dying after the first attempt: {attempts:?}"
    );
    assert!(
        node.turns.iter().all(|t| !t.text.starts_with("prior turn")),
        "compare reset must not resurrect the pre-reset transcript: {:?}",
        node.turns
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn compare_watchdog_retries_keep_the_operators_ask_answer_after_transcript_resets() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("compare-ask-retry"));
    std::fs::create_dir_all(&dir).unwrap();
    // Every invocation (fresh prompt or session resume) is captured per
    // counter. The first fresh attempt asks a question; the resumed reply and
    // both fresh watchdog retries then fail, so the last retry's prompt must
    // carry the operator's answer even though compare reset the transcript —
    // and with it the human turn — after the first retry.
    let script = dir.join("askcli.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh
count_file='{0}/count'
n=$(cat \"$count_file\" 2>/dev/null || echo 0)
n=$((n + 1))
echo \"$n\" > \"$count_file\"
cat > \"{0}/prompt-$n.txt\"
case \"$n\" in
  1) printf 'ASK: which format?\\n'; exit 0 ;;
  4) printf 'final compare report\\n'; exit 1 ;;
  *) printf 'failing attempt %s\\n' \"$n\"; exit 1 ;;
esac
",
            dir.display()
        ),
    )
    .unwrap();
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "askcli".to_string(),
        crate::config::HarnessOverride {
            transcript_chat: Some(true),
            command: Some(vec!["sh".into(), script.display().to_string()]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    let mut compare = echo_task("compare", &["a", "b"]);
    compare.harness = "askcli".into();
    compare.in_field = "compare these".into();
    compare.view = Some("compare".into());
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: Some(crate::config::Watchdog {
            retry: Some(2),
            nudges: Some(0),
            ask: Some(true),
            ..Default::default()
        }),
        name: "compare-ask-retry".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &[]), compare],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = tokio::spawn({
        let tr = tr.clone();
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let s = em.snapshot();
            if s.nodes["compare"].status == TaskStatus::Waiting
                && !s.nodes["compare"].questions.is_empty()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("compare parks on its question");
    tr.answer_question(&em, "compare", Some(1), "use CSV", None)
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("drive settles")
        .unwrap();

    let node = &em.snapshot().nodes["compare"];
    assert_eq!(
        node.status,
        TaskStatus::Failed,
        "the failing script exhausts both retries: {}",
        node.stderr
    );
    let attempts = &tr.art.manifest.snapshot().tasks["compare"].attempts;
    assert!(
        attempts.contains_key("r0") && attempts.contains_key("r1") && attempts.contains_key("r2"),
        "both watchdog retries really ran: {:?}",
        attempts.keys().collect::<Vec<_>>()
    );
    // Invocation 4 is the second fresh retry: its prompt is rebuilt after the
    // first retry already wiped the transcript (and the human turn with it).
    // The answer must still arrive through the surviving question record.
    let last = std::fs::read_to_string(dir.join("prompt-4.txt"))
        .expect("the second retry rendered a fresh prompt");
    assert!(
        last.contains("use CSV"),
        "the operator's ASK answer must survive every transcript reset in the watchdog cycle: {last}"
    );
    assert!(
        last.contains("Earlier the task asked") && last.contains("which format?"),
        "the exchange is reconstructed with its question, not as a bare clarification: {last}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn compare_retry_prompts_keep_operator_answers_in_chronological_order() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("compare-ask-order"));
    std::fs::create_dir_all(&dir).unwrap();
    // Two questions in two different attempts: the first answer's human turn
    // is erased by the compare transcript reset, the second one is still
    // visible when the next retry rebuilds its prompt. The rebuilt context
    // must keep the chronological order — the first answer is what the
    // second one corrects, so it has to come first.
    let script = dir.join("askcli.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh
count_file='{0}/count'
n=$(cat \"$count_file\" 2>/dev/null || echo 0)
n=$((n + 1))
echo \"$n\" > \"$count_file\"
cat > \"{0}/prompt-$n.txt\"
case \"$n\" in
  1) printf 'ASK: which format?\\n'; exit 0 ;;
  3) printf 'ASK: really, which format?\\n'; exit 0 ;;
  *) printf 'failing attempt %s\\n' \"$n\"; exit 1 ;;
esac
",
            dir.display()
        ),
    )
    .unwrap();
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "askcli".to_string(),
        crate::config::HarnessOverride {
            transcript_chat: Some(true),
            command: Some(vec!["sh".into(), script.display().to_string()]),
            prompt_via: Some(PromptVia::Stdin),
            ..Default::default()
        },
    );
    let mut compare = echo_task("compare", &["a", "b"]);
    compare.harness = "askcli".into();
    compare.in_field = "compare these".into();
    compare.view = Some("compare".into());
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: Some(crate::config::Watchdog {
            retry: Some(2),
            nudges: Some(0),
            ask: Some(true),
            ..Default::default()
        }),
        name: "compare-ask-order".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &[]), compare],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let worker = tokio::spawn({
        let tr = tr.clone();
        let em = em.clone();
        async move { tr.run_all(&em).await }
    });
    for (index, answer) in [
        (1usize, "use CSV"),
        (2usize, "actually JSON, never mind CSV"),
    ] {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let s = em.snapshot();
                if s.nodes["compare"].status == TaskStatus::Waiting
                    && s.nodes["compare"].questions.len() == index
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("compare parks on each question");
        tr.answer_question(&em, "compare", Some(index), answer, None)
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("drive settles")
        .unwrap();

    assert_eq!(
        em.snapshot().nodes["compare"].status,
        TaskStatus::Failed,
        "the failing script exhausts both retries"
    );
    // Invocation 5 is the final fresh retry. Its prompt must mention both
    // answers — the first reconstructed from the surviving question record,
    // the second still present as a human turn — in the order the operator
    // gave them, so the newer correction wins.
    let last = std::fs::read_to_string(dir.join("prompt-5.txt"))
        .expect("the final retry rendered a fresh prompt");
    let first = last.find("use CSV");
    let second = last.find("actually JSON, never mind CSV");
    assert!(
        first.is_some() && second.is_some(),
        "both answers survive the transcript resets: {last}"
    );
    assert!(
        first.unwrap() < second.unwrap(),
        "the first answer must precede the correction that explicitly overrides it: {last}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn derby_harness_script(dir: &std::path::Path, correct_on_fix: bool) -> PathBuf {
    let blind = crate::derby::blinding("sup-1", &["a".into(), "b".into()]);
    let letters: Vec<_> = blind.iter().map(|b| b.letter.clone()).collect();
    let rubric = crate::derby::default_rubric();
    let mut approaches = Vec::new();
    let mut scores = Vec::new();
    let mut verdicts = Vec::new();
    for (i, assignment) in blind.iter().enumerate() {
        let quote = if correct_on_fix {
            format!("say {}", assignment.dep)
        } else {
            format!("missing quote {}", assignment.dep)
        };
        approaches.push(serde_json::json!({
            "id": format!("ap-{i}"),
            "arm": assignment.letter,
            "title": format!("{} approach", assignment.dep),
            "anchor": {"kind":"quote","quote":quote}
        }));
        for criterion in &rubric {
            scores.push(serde_json::json!({
                "arm": assignment.letter,
                "criterion": criterion.key,
                "score": if criterion.key == "task-solved" { 1 } else { 2 },
                "evidence": {"kind":"metric","metric":"check.exit_code"},
                "note": "fixture"
            }));
        }
        verdicts.push(serde_json::json!({
            "arm": assignment.letter,
            "score": 7,
            "strengths": ["fixture strength"],
            "weaknesses": ["fixture limitation"]
        }));
    }
    let valid = serde_json::to_string_pretty(&serde_json::json!({
        "version": 1,
        "arms": letters,
        "rubric": rubric,
        "approaches": approaches,
        "scores": scores,
        "verdicts": verdicts,
        "difference": {"exists": false, "answer": "No difference in this fixture."}
    }))
    .unwrap();
    let mut first: serde_json::Value = serde_json::from_str(&valid).unwrap();
    first["approaches"][0]["anchor"]["quote"] = "this passage does not exist".into();
    let path = dir.join("derbycli.sh");
    let copy_path = dir.join("derby-handoff-prompt.txt");
    let copy = copy_path.display();
    std::fs::write(
        &path,
        format!(
            r#"#!/bin/sh
if test ! -f '{copy}' && grep -q 'Zori continuation handoff' "$2"; then
cp "$2" '{copy}'
fi
if grep -q 'FULL corrected' "$2"; then
cat <<'REPLY'
corrected analysis

```zori-derby
{valid}
```
REPLY
else
cat <<'REPLY'
first derby analysis

```zori-derby
{first}
```
REPLY
fi
"#
        ),
    )
    .unwrap();
    path
}

async fn derby_gate_fixture(dir: &std::path::Path) -> (TrackedRun, Emitter) {
    derby_gate_fixture_mode(dir, false).await
}

async fn derby_gate_fixture_mode(
    dir: &std::path::Path,
    correct_on_fix: bool,
) -> (TrackedRun, Emitter) {
    std::fs::create_dir_all(dir).unwrap();
    let script = derby_harness_script(dir, correct_on_fix);
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "derbycli".to_string(),
        crate::config::HarnessOverride {
            transcript_chat: Some(true),
            command: Some(vec!["sh".into(), script.display().to_string()]),
            prompt_via: Some(PromptVia::File),
            prompt_file_flag: Some("--prompt-file".into()),
            ..Default::default()
        },
    );
    let mut derby = echo_task("derby", &["a", "b"]);
    derby.harness = "derbycli".into();
    derby.in_field = "judge these".into();
    derby.view = Some("derby".into());
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: Some(crate::config::Watchdog {
            retry: Some(0),
            nudges: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "derby-gate".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &[]), derby],
        failover: None,
    };
    supervised_fixture(dir, flow).await
}

#[tokio::test]
async fn derby_gate_nudges_unanchored_quotes_and_accepts_the_correction() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("derby-gate-ok"));
    std::fs::create_dir_all(&dir).unwrap();
    let script = derby_harness_script(&dir, true);
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "derbycli".to_string(),
        crate::config::HarnessOverride {
            transcript_chat: Some(true),
            command: Some(vec!["sh".into(), script.display().to_string()]),
            prompt_via: Some(PromptVia::File),
            prompt_file_flag: Some("--prompt-file".into()),
            ..Default::default()
        },
    );
    let mut derby = echo_task("derby", &["a", "b"]);
    derby.harness = "derbycli".into();
    derby.in_field = "judge these".into();
    derby.view = Some("derby".into());
    let flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: None,
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: Some(crate::config::Watchdog {
            retry: Some(0),
            nudges: Some(0),
            ask: Some(false),
            ..Default::default()
        }),
        name: "derby-gate".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(1),
        tasks: vec![echo_task("a", &[]), echo_task("b", &[]), derby],
        failover: None,
    };
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let state = em.snapshot();
    let node = &state.nodes["derby"];
    assert_eq!(node.status, TaskStatus::Done, "{}", node.stderr);
    let mark = node.derby.as_ref().expect("derby mark recorded");
    assert_eq!(mark.fix_rounds, 1);
    assert_eq!(mark.state, "ok");
    // The correction is schema-valid, but quotes are deliberately unanchored in
    // the no-artifact echo fixture only when correct_on_fix is false. Here the
    // final reply is valid and must have consumed exactly one repair round.
    assert!(node.turns.iter().any(|t| t.role == Role::System
        && t.text.contains("derby block needs fixing")
        && t.text.contains("round 1/2")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn handoff_continue_of_a_derby_judge_keeps_the_blind_dossier() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("derby-handoff-blind"));
    let (tr, em) = derby_gate_fixture_mode(&dir, true).await;
    tr.run_all(&em).await;
    assert_eq!(em.snapshot().nodes["derby"].status, TaskStatus::Done);

    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "derby")
            .expect("settled derby judge can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.unwrap();

    let node = &em.snapshot().nodes["derby"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    let prompt = std::fs::read_to_string(dir.join("derby-handoff-prompt.txt"))
        .expect("the derby fixture captured the fresh-session handoff prompt");
    assert!(
        prompt.contains("# Zori continuation handoff"),
        "handoff brief missing: {prompt}"
    );
    assert!(
        prompt.contains("# Derby evidence") && prompt.contains("## Arm order"),
        "the fresh judge session must receive the blind evidence dossier: {prompt}"
    );
    assert!(
        !prompt.contains(
            "
# a
"
        ) && !prompt.contains(
            "
# b
"
        ),
        "standard dependency sections would expose participant ids: {prompt}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn frozen_derby_dossier_currency_tracks_participants_and_judge_settings() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("derby-dossier-currency"));
    let (tr, em) = derby_gate_fixture_mode(&dir, true).await;
    tr.run_all(&em).await;
    assert_eq!(em.snapshot().nodes["derby"].status, TaskStatus::Done);

    let task_dir = tr.art.dirs.task_dir("derby");
    let dossier: crate::derby::Dossier = serde_json::from_str(
        &std::fs::read_to_string(task_dir.join("derby-dossier.json")).unwrap(),
    )
    .unwrap();
    assert!(
        !dossier.evidence.is_empty(),
        "a dossier frozen by this version carries evidence fingerprints"
    );
    let task = tr.task("derby").expect("derby task");
    let arm_tasks = tr.derby_arm_tasks(&task);
    let snap = em.snapshot();
    assert!(
        crate::derby::frozen_dossier_current(
            &dossier,
            tr.art.dirs.root(),
            &snap,
            &task,
            &arm_tasks
        ),
        "nothing moved since the freeze: the dossier is current"
    );

    // A participant rerun regenerates its output (or patch): stale.
    let mut tampered = snap.clone();
    tampered.nodes.get_mut("a").unwrap().output = "rewritten arm report".into();
    assert!(
        !crate::derby::frozen_dossier_current(
            &dossier,
            tr.art.dirs.root(),
            &tampered,
            &task,
            &arm_tasks
        ),
        "a rerun participant's new output invalidates the freeze"
    );

    // Even a rerun whose visible output and diff are byte-identical moves the
    // objective evidence: the check runs inside the arm worktree, where
    // ignored files invisible to the patch still change its verdict. Any new
    // attempt therefore invalidates the freeze on its own.
    let mut reattempted = snap.clone();
    let span = reattempted.nodes["a"]
        .attempts
        .last()
        .cloned()
        .expect("the arm ran at least once");
    reattempted.nodes.get_mut("a").unwrap().attempts.push(span);
    assert!(
        !crate::derby::frozen_dossier_current(
            &dossier,
            tr.art.dirs.root(),
            &reattempted,
            &task,
            &arm_tasks
        ),
        "a new participant attempt invalidates the freeze even with identical output"
    );

    // Judge settings are part of the freeze too: rubric sentences and the
    // objective check command both shape the evidence.
    let mut edited = task.clone();
    edited.in_field = format!("{}\ncriterion timing: favour fast arms", task.in_field);
    assert!(
        !crate::derby::frozen_dossier_current(
            &dossier,
            tr.art.dirs.root(),
            &snap,
            &edited,
            &arm_tasks
        ),
        "a rubric correction invalidates the freeze"
    );
    let mut checked = task.clone();
    checked.check = Some("make test".into());
    assert!(
        !crate::derby::frozen_dossier_current(
            &dossier,
            tr.art.dirs.root(),
            &snap,
            &checked,
            &arm_tasks
        ),
        "a check-command correction invalidates the freeze"
    );
    let mut repeated = task.clone();
    repeated.check_repeats = Some(2);
    assert!(
        !crate::derby::frozen_dossier_current(
            &dossier,
            tr.art.dirs.root(),
            &snap,
            &repeated,
            &arm_tasks
        ),
        "a check-repeat correction invalidates the freeze"
    );

    // Freezes from before fingerprints existed fail safe: rebuild, never trust.
    let mut legacy = dossier.clone();
    legacy.evidence.clear();
    assert!(
        !crate::derby::frozen_dossier_current(
            &legacy,
            tr.art.dirs.root(),
            &snap,
            &task,
            &arm_tasks
        ),
        "a fingerprint-less freeze counts as stale"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn handoff_continue_of_a_derby_judge_rebuilds_a_stale_dossier() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("derby-handoff-stale"));
    let (tr, em) = derby_gate_fixture_mode(&dir, true).await;
    tr.run_all(&em).await;
    assert_eq!(em.snapshot().nodes["derby"].status, TaskStatus::Done);

    // A successful participant rerun invalidates the judge. The echo arms are
    // deterministic, so simulate the rerun's visible effect exactly where the
    // dossier reads it: the participant's final output in the run state.
    let _ = em.mutate_node_detail("a", |n| {
        n.replace_output("rewritten arm report after rerun");
    });

    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "derby")
            .expect("settled derby judge can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.unwrap();

    let node = &em.snapshot().nodes["derby"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    let prompt = std::fs::read_to_string(dir.join("derby-handoff-prompt.txt"))
        .expect("the derby fixture captured the fresh-session handoff prompt");
    assert!(
        prompt.contains("# Derby evidence"),
        "the judge still receives a blind dossier: {prompt}"
    );
    assert!(
        prompt.contains("rewritten arm report after rerun"),
        "the handoff judges the participant's current evidence, not the stale freeze: {prompt}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn derby_gate_exhausts_two_fix_rounds_and_still_settles_done() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("derby-gate-exhausted"));
    let (tr, em) = derby_gate_fixture(&dir).await;
    tr.run_all(&em).await;
    let state = em.snapshot();
    let node = &state.nodes["derby"];
    assert_eq!(
        node.status,
        TaskStatus::Done,
        "a bad block never fails the node"
    );
    let mark = node.derby.as_ref().expect("derby mark recorded");
    assert_eq!(mark.fix_rounds, crate::derby::MAX_DERBY_FIXES);
    assert_eq!(mark.state, "partial");
    assert_eq!(mark.unanchored, 2);
    let rounds = node
        .turns
        .iter()
        .filter(|t| t.role == Role::System && t.text.contains("derby block needs fixing"))
        .count();
    assert_eq!(rounds, 2, "exactly the bounded two fix requests");
    assert_eq!(mark.blinding.len(), 2);
    assert!(mark
        .blinding
        .iter()
        .all(|b| b.letter == "A" || b.letter == "B"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_of_a_derby_node_resets_the_fix_budget_and_transcript() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("derby-gate-rerun"));
    let (tr, em) = derby_gate_fixture(&dir).await;
    tr.run_all(&em).await;
    let before = em.snapshot();
    let first = &before.nodes["derby"];
    assert_eq!(
        first.derby.as_ref().unwrap().fix_rounds,
        crate::derby::MAX_DERBY_FIXES
    );
    assert_eq!(
        first.turns.iter().filter(|t| t.role == Role::Agent).count(),
        3,
        "the exhausted first run records three agent turns"
    );

    tr.rerun(&em, "derby").await.unwrap();

    let state = em.snapshot();
    let node = &state.nodes["derby"];
    assert_eq!(node.status, TaskStatus::Done);
    assert_eq!(
        node.turns.iter().filter(|t| t.role == Role::Agent).count(),
        3,
        "the rerun re-records its own transcript instead of appending to the stale one"
    );
    let mark = node.derby.as_ref().expect("derby mark recorded");
    assert_eq!(mark.fix_rounds, crate::derby::MAX_DERBY_FIXES);
    assert_eq!(mark.state, "partial");
    assert_eq!(mark.unanchored, 2);
    let rounds = node
        .turns
        .iter()
        .filter(|t| t.role == Role::System && t.text.contains("derby block needs fixing"))
        .count();
    assert_eq!(
        rounds, 2,
        "the fresh attempt gets its own bounded two fix requests"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- dynamic orchestration: spawn, verdict iterations, holds and approvals ----

fn orchestrated_echo_flow(mode: crate::config::OrchestrationMode) -> Flow {
    let mut flow = Flow {
        mode: crate::config::FlowMode::Pipeline,
        crew: None,
        orchestration: Some(crate::config::Orchestration {
            mode,
            max_nodes: Some(12),
            max_depth: Some(3),
            max_review_rounds: Some(2),
            allowed_huskies: vec![],
            max_parallel: None,
            timeout_minutes: None,
        }),
        skills: vec![],
        skills_dirs: vec![],
        team_context: None,
        watchdog: None,
        name: "orch".into(),
        harnesses: BTreeMap::new(),
        inputs: BTreeMap::new(),
        cwd: None,
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(4),
        tasks: vec![
            echo_task("executor", &[]),
            echo_task("deploy", &["executor"]),
        ],
        failover: None,
    };
    flow.tasks[0].in_field = "implement the feature".into();
    flow
}

async fn orchestration_fixture(
    dir: &std::path::Path,
    mode: crate::config::OrchestrationMode,
) -> (TrackedRun, Emitter) {
    let (tr, em) = supervised_fixture(dir, orchestrated_echo_flow(mode)).await;
    let ctrl = crate::control::RunControl::new(
        "http://127.0.0.1:0".into(),
        crate::control::AgentTokenStore::new(),
    );
    (tr.with_control(Some(ctrl)), em)
}

fn mark_done(em: &Emitter, id: &str, output: &str) {
    em.mutate(|st| {
        let n = st.nodes.get_mut(id).expect(id);
        n.status = TaskStatus::Done;
        n.output = output.into();
        n.session = Some(SessionRef::Echo);
    })
    .unwrap();
}

fn reviewer_task(id: &str, target: &str) -> Task {
    let mut reviewer = echo_task(id, &[target]);
    reviewer.reviews = Some(target.into());
    reviewer.in_field = format!("review {target} and submit a structured verdict");
    reviewer
}

#[tokio::test]
async fn upstream_detail_hydration_error_fails_admission_instead_of_empty_input() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-strict-hydration"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Assisted).await;
    let _ = em.mutate_node_detail("executor", |n| {
        n.replace_output("authoritative upstream output".to_owned());
    });
    em.set_status("executor", TaskStatus::Done);
    em.read(|st| {
        let node = &st.nodes["executor"];
        assert!(node.detail.as_ref().is_some_and(|detail| detail.synced));
        assert!(node.output.is_empty(), "terminal detail must be evicted");
    });
    std::fs::rename(
        dir.join("run/tasks/executor/activity.jsonl"),
        dir.join("run/tasks/executor/activity.jsonl.missing"),
    )
    .unwrap();

    let task = tr.task("deploy").unwrap();
    let error = match tr.initial_mode_for_task(&em, &task) {
        Err(error) => error,
        Ok(_) => panic!("missing upstream journal must fail admission"),
    };
    let rendered = format!("{error:#}");
    assert!(
        rendered.contains("executor"),
        "strict hydration error identifies the unreadable upstream node: {rendered}"
    );

    std::fs::rename(
        dir.join("run/tasks/executor/activity.jsonl.missing"),
        dir.join("run/tasks/executor/activity.jsonl"),
    )
    .unwrap();
    match tr.initial_mode_for_task(&em, &task) {
        Ok(ExecMode::FirstRun { outputs, .. }) => assert_eq!(
            outputs.get("executor").map(String::as_str),
            Some("authoritative upstream output")
        ),
        _ => panic!("restored journal must hydrate into upstream execution input"),
    }
}

#[tokio::test]
async fn autonomous_spawn_and_verdict_build_versioned_iteration_chain() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-auto"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Autonomous).await;
    mark_done(&em, "executor", "implementation v1");

    let spawn = tr
        .orchestrated_spawn(
            &em,
            OrchestrationCaller::Agent {
                node_id: "executor",
            },
            reviewer_task("reviewer", "executor"),
            Some("independent review".into()),
        )
        .expect("autonomous spawn commits");
    assert_eq!(spawn.added, vec!["reviewer"]);
    assert_eq!(spawn.depth, 1);
    assert_eq!(spawn.held_downstream, vec!["deploy"]);
    let snap = em.snapshot();
    assert_eq!(snap.nodes["reviewer"].depth, 1);
    assert_eq!(snap.nodes["reviewer"].review_round, 1);
    assert_eq!(
        snap.nodes["reviewer"].spawned_by.as_deref(),
        Some("executor")
    );
    assert_eq!(snap.nodes["reviewer"].reviews.as_deref(), Some("executor"));
    assert!(
        snap.nodes["deploy"]
            .depends_on
            .iter()
            .any(|d| d == "reviewer"),
        "deploy is rewired behind the reviewer: {:?}",
        snap.nodes["deploy"].depends_on
    );

    em.mutate(|st| st.nodes.get_mut("reviewer").unwrap().status = TaskStatus::Running)
        .unwrap();
    let outcome = tr
        .submit_verdict(
            &em,
            "reviewer",
            None,
            crate::state::VerdictKind::ChangesRequested,
            Some("one high finding".into()),
            vec![crate::state::ReviewFinding {
                severity: crate::state::FindingSeverity::High,
                message: "close the EOF race".into(),
                file: Some("src/runner/acp.rs".into()),
                line: Some(214),
            }],
            None,
            OrchestrationCaller::Agent {
                node_id: "reviewer",
            },
        )
        .expect("changes_requested spawns the next iteration");
    assert_eq!(outcome.spawned_nodes, vec!["executor-v2", "reviewer-v2"]);
    assert!(!outcome.escalated);

    let snap = em.snapshot();
    for old in ["executor", "reviewer"] {
        assert_eq!(
            snap.nodes[old].iteration,
            Some(1),
            "{old} is versioned as v1"
        );
    }
    assert_eq!(snap.nodes["executor-v2"].iteration, Some(2));
    assert_eq!(
        snap.nodes["executor-v2"].continues.as_deref(),
        Some("executor")
    );
    assert_eq!(snap.nodes["executor-v2"].depends_on, vec!["reviewer"]);
    assert_eq!(snap.nodes["reviewer-v2"].iteration, Some(2));
    assert_eq!(
        snap.nodes["reviewer-v2"].continues.as_deref(),
        Some("reviewer")
    );
    assert_eq!(
        snap.nodes["reviewer-v2"].reviews.as_deref(),
        Some("executor-v2")
    );
    assert_eq!(snap.nodes["reviewer-v2"].review_round, 2);
    for id in ["reviewer", "executor-v2", "reviewer-v2"] {
        assert!(
            tr.task(id).unwrap().skills.iter().any(|s| s == "zori-team"),
            "dynamic orchestration node {id} carries the teamwork skill"
        );
    }
    assert_eq!(
        snap.nodes["reviewer"]
            .review_verdict
            .as_ref()
            .unwrap()
            .spawned_nodes,
        outcome.spawned_nodes
    );

    let deploy_deps = &snap.nodes["deploy"].depends_on;
    assert!(
        deploy_deps.iter().any(|d| d == "executor-v2"),
        "{deploy_deps:?}"
    );
    assert!(
        deploy_deps.iter().any(|d| d == "reviewer-v2"),
        "{deploy_deps:?}"
    );
    assert!(
        !deploy_deps.iter().any(|d| d == "reviewer"),
        "{deploy_deps:?}"
    );
    assert!(
        !deploy_deps.iter().any(|d| d == "executor"),
        "{deploy_deps:?}"
    );
    let pos = |id: &str| {
        snap.levels
            .iter()
            .position(|level| level.iter().any(|x| x == id))
            .unwrap()
    };
    assert!(pos("executor") < pos("reviewer"));
    assert!(pos("reviewer") < pos("executor-v2"));
    assert!(pos("executor-v2") < pos("reviewer-v2"));
    assert!(pos("reviewer-v2") < pos("deploy"));
    assert!(!tr.is_held_by_orchestration(&snap, "deploy"));

    // Iteration continuation chooses `Continue`, not `Resume`: the execution
    // layer will build a fresh worktree and apply upstream patches while still
    // resuming the previous session handle.
    let continued_task = tr.task("executor-v2").unwrap();
    match tr.initial_mode_for_task(&em, &continued_task) {
        Ok(ExecMode::Continue {
            source_node,
            session,
            ..
        }) => {
            assert_eq!(source_node, "executor");
            assert!(matches!(session, SessionRef::Echo));
        }
        _ => panic!("executor-v2 must continue executor's session"),
    }
    let fallback = tr.continue_fallback_mode(
        &em,
        &continued_task,
        &ExecMode::Continue {
            source_node: "executor".into(),
            session: SessionRef::Echo,
            outputs: HashMap::new(),
            operator_context: None,
        },
    );
    match fallback {
        Ok(ExecMode::FirstRun {
            operator_context, ..
        }) => {
            let context = operator_context.expect("fallback carries prior context");
            assert!(context.contains("# Original task from the first iteration"));
            assert!(context.contains("implement the feature"));
            assert!(context.contains("# Previous iteration (executor)"));
            assert!(context.contains("implementation v1"));
        }
        _ => panic!("fallback must be a fresh first run"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn verdict_requires_done_target_and_is_idempotent() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-idem"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Autonomous).await;
    let spawn = tr
        .orchestrated_spawn(
            &em,
            OrchestrationCaller::Agent {
                node_id: "executor",
            },
            reviewer_task("reviewer", "executor"),
            None,
        )
        .unwrap();
    assert_eq!(spawn.added, vec!["reviewer"]);
    let err = tr
        .submit_verdict(
            &em,
            "reviewer",
            None,
            crate::state::VerdictKind::Approved,
            None,
            vec![],
            None,
            OrchestrationCaller::Agent {
                node_id: "reviewer",
            },
        )
        .unwrap_err();
    assert!(err.to_string().contains("not done"), "{err}");

    mark_done(&em, "executor", "implementation v1");
    tr.submit_verdict(
        &em,
        "reviewer",
        None,
        crate::state::VerdictKind::Approved,
        Some("looks good".into()),
        vec![],
        None,
        OrchestrationCaller::Agent {
            node_id: "reviewer",
        },
    )
    .unwrap();
    let second = tr
        .submit_verdict(
            &em,
            "reviewer",
            None,
            crate::state::VerdictKind::Approved,
            Some("duplicate".into()),
            vec![],
            None,
            OrchestrationCaller::Agent {
                node_id: "reviewer",
            },
        )
        .unwrap_err();
    assert!(second.to_string().contains("already submitted"), "{second}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn assisted_spawn_waits_for_operator_then_commits_and_rewires() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-assisted"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Assisted).await;
    mark_done(&em, "executor", "implementation v1");
    let outcome = tr
        .orchestrated_spawn(
            &em,
            OrchestrationCaller::Agent {
                node_id: "executor",
            },
            reviewer_task("reviewer", "executor"),
            Some("please review".into()),
        )
        .expect("assisted spawn is queued");
    assert!(outcome.added.is_empty());
    let action = outcome.action.expect("pending spawn action");
    assert_eq!(action.id, "act-1");
    let snap = em.snapshot();
    assert!(!snap.nodes.contains_key("reviewer"));
    assert!(tr.is_held_by_orchestration(&snap, "deploy"));

    let approved = tr
        .approve_action(&em, "act-1", None, None)
        .expect("operator approval");
    assert_eq!(approved.added, vec!["reviewer"]);
    let snap = em.snapshot();
    assert!(snap.nodes.contains_key("reviewer"));
    assert!(snap.nodes["deploy"]
        .depends_on
        .iter()
        .any(|d| d == "reviewer"));
    assert!(!tr.is_held_by_orchestration(&snap, "deploy"));
    assert_eq!(
        snap.pending_actions[0].status,
        crate::state::PendingActionStatus::Approved
    );
    assert!(tr
        .approve_action(&em, "act-1", None, None)
        .unwrap_err()
        .to_string()
        .contains("already resolved"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn assisted_rejecting_spawn_accepts_current_branch() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-reject"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Assisted).await;
    mark_done(&em, "executor", "implementation v1");
    let outcome = tr
        .orchestrated_spawn(
            &em,
            OrchestrationCaller::Agent {
                node_id: "executor",
            },
            reviewer_task("reviewer", "executor"),
            None,
        )
        .unwrap();
    assert!(outcome.action.is_some());
    tr.reject_action(&em, "act-1", Some("current implementation accepted"))
        .expect("operator rejection");
    let snap = em.snapshot();
    assert!(!snap.nodes.contains_key("reviewer"));
    assert!(!tr.is_held_by_orchestration(&snap, "deploy"));
    assert_eq!(
        snap.pending_actions[0].status,
        crate::state::PendingActionStatus::Rejected
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn assisted_feedback_iteration_commits_v2_pair_on_approval() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-fb-assisted"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Assisted).await;
    mark_done(&em, "executor", "implementation v1");
    // The operator directly commits the initial reviewer; only the agent's
    // iteration mutation needs approval in this test.
    tr.orchestrated_spawn(
        &em,
        OrchestrationCaller::Operator,
        reviewer_task("reviewer", "executor"),
        None,
    )
    .unwrap();
    let outcome = tr
        .submit_verdict(
            &em,
            "reviewer",
            None,
            crate::state::VerdictKind::ChangesRequested,
            Some("needs work".into()),
            vec![],
            None,
            OrchestrationCaller::Agent {
                node_id: "reviewer",
            },
        )
        .expect("feedback action queued");
    assert!(outcome.added.is_empty());
    assert!(outcome.action.is_some());
    let snap = em.snapshot();
    assert!(!snap.nodes.contains_key("executor-v2"));
    assert!(tr.is_held_by_orchestration(&snap, "deploy"));

    // Restart recovery marks every non-terminal node Stale. Approval must
    // still perform the same atomic rewiring a live pending node would get.
    em.mutate(|st| {
        let n = st.nodes.get_mut("deploy").unwrap();
        n.status = TaskStatus::Stale;
        n.recovered_at = Some(now_secs());
    })
    .unwrap();
    let approved = tr
        .approve_action(&em, "act-1", None, None)
        .expect("approve iteration");
    assert_eq!(approved.added, vec!["executor-v2", "reviewer-v2"]);
    let snap = em.snapshot();
    assert!(snap.nodes.contains_key("executor-v2"));
    assert!(snap.nodes.contains_key("reviewer-v2"));
    assert_eq!(
        snap.nodes["reviewer"]
            .review_verdict
            .as_ref()
            .unwrap()
            .spawned_nodes,
        approved.added
    );
    assert!(!tr.is_held_by_orchestration(&snap, "deploy"));
    assert!(snap.nodes["deploy"]
        .depends_on
        .iter()
        .any(|d| d == "reviewer-v2"));
    assert!(snap.nodes["deploy"]
        .depends_on
        .iter()
        .any(|d| d == "executor-v2"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn assisted_approval_can_rewire_restart_stale_downstream() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-stale-approve"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Assisted).await;
    mark_done(&em, "executor", "implementation v1");
    let outcome = tr
        .orchestrated_spawn(
            &em,
            OrchestrationCaller::Agent {
                node_id: "executor",
            },
            reviewer_task("reviewer", "executor"),
            None,
        )
        .unwrap();
    assert!(outcome.action.is_some());
    // A console restart honestly marks every non-terminal node Stale. The
    // surviving operator action must still be committable afterwards; without
    // that, restart recovery would strand assisted approvals forever.
    em.mutate(|st| {
        let n = st.nodes.get_mut("deploy").unwrap();
        n.status = TaskStatus::Stale;
        n.recovered_at = Some(now_secs());
    })
    .unwrap();
    let approved = tr
        .approve_action(&em, "act-1", None, None)
        .expect("stale downstream may be rewired after restart recovery");
    assert_eq!(approved.added, vec!["reviewer"]);
    let snap = em.snapshot();
    assert!(snap.nodes["deploy"]
        .depends_on
        .iter()
        .any(|d| d == "reviewer"));
    assert_eq!(snap.nodes["deploy"].status, TaskStatus::Stale);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn continuation_resume_failure_falls_back_to_self_contained_first_run() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-continue-fallback"));
    let log_dir = dir.join("prompts");
    std::fs::create_dir_all(&log_dir).unwrap();
    let script_path = dir.join("flaky-claude.sh");
    let script = r#"#!/bin/sh
prompt=$(cat)
mkdir -p __LOGDIR__
n=$(ls __LOGDIR__/prompt-* 2>/dev/null | wc -l)
n=$((n + 1))
printf '%s' "$prompt" > "__LOGDIR__/prompt-$n"
printf '%s\n' '{"type":"system","subtype":"init","session_id":"claude-v1"}'
case " $* " in
  *' --resume '*)
    printf '%s\n' '{"type":"assistant","session_id":"claude-v1","message":{"content":[{"type":"text","text":"partial resume output"}]}}'
    exit 1
    ;;
esac
case "$prompt" in
  *'# Original task from the first iteration'*'# Previous iteration (executor)'*)
    result='fallback completed'
    ;;
  *)
    result='iteration output'
    ;;
esac
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s","session_id":"claude-v1"}\n' "$result"
"#;
    std::fs::write(
        &script_path,
        script.replace("__LOGDIR__", &log_dir.display().to_string()),
    )
    .unwrap();
    let yaml = format!(
        r#"
name: continue-fallback
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 8
harnesses:
  claude:
    command: [sh, {script}]
tasks:
  - {{id: executor, harness: claude, in: implement the original assignment, workspace: task}}
  - {{id: reviewer, harness: echo, in: review, depends_on: [executor], reviews: executor, workspace: task}}
  - {{id: executor-v2, harness: claude, in: fix the review findings, depends_on: [reviewer], continues: executor, workspace: task}}
"#,
        script = script_path.display()
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let snap = em.snapshot();
    assert_eq!(
        snap.nodes["executor-v2"].status,
        TaskStatus::Done,
        "stderr: {}",
        snap.nodes["executor-v2"].stderr
    );
    assert_eq!(snap.nodes["executor-v2"].output, "fallback completed");
    assert!(snap.nodes["executor-v2"].turns.iter().any(|t| {
        t.role == Role::System && t.text.contains("session resume from 'executor' failed")
    }));
    let fallback_prompt = std::fs::read_to_string(log_dir.join("prompt-3"))
        .expect("first run, broken resume, then fallback prompt");
    assert!(fallback_prompt.contains("implement the original assignment"));
    assert!(fallback_prompt.contains("# Previous iteration (executor)"));
    assert!(fallback_prompt.contains("iteration output"));
    assert!(fallback_prompt.contains("fix the review findings"));
    assert_eq!(snap.nodes["executor"].output, "iteration output");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn continuation_fallback_is_used_exactly_once() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-continue-fallback-once"));
    let log_dir = dir.join("prompts");
    std::fs::create_dir_all(&log_dir).unwrap();
    let script_path = dir.join("fallback-once-claude.sh");
    let script = r#"#!/bin/sh
prompt=$(cat)
mkdir -p __LOGDIR__
n=$(ls __LOGDIR__/prompt-* 2>/dev/null | wc -l)
n=$((n + 1))
printf '%s' "$prompt" > "__LOGDIR__/prompt-$n"
printf '%s
' '{"type":"system","subtype":"init","session_id":"claude-v1"}'
case " $* " in
  *' --resume '*)
    printf '%s
' '{"type":"assistant","session_id":"claude-v1","message":{"content":[{"type":"text","text":"partial resume output"}]}}'
    exit 1
    ;;
esac
case "$prompt" in
  *'# Original task from the first iteration'*)
    if [ "$n" -eq 3 ]; then
      printf '%s
' '{"type":"assistant","session_id":"claude-v1","message":{"content":[{"type":"text","text":"fallback attempt failed"}]}}'
      exit 1
    fi
    result='later fallback unexpectedly succeeded'
    ;;
  *)
    result='iteration output'
    ;;
esac
printf '{"type":"result","subtype":"success","is_error":false,"result":"%s","session_id":"claude-v1"}
' "$result"
"#;
    std::fs::write(
        &script_path,
        script.replace("__LOGDIR__", &log_dir.display().to_string()),
    )
    .unwrap();
    let yaml = format!(
        r#"
name: continue-fallback-once
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 8
harnesses:
  claude:
    command: [sh, {script}]
tasks:
  - {{id: executor, harness: claude, in: implement the original assignment, workspace: task}}
  - {{id: reviewer, harness: echo, in: review, depends_on: [executor], reviews: executor, workspace: task}}
  - {{id: executor-v2, harness: claude, in: fix the review findings, depends_on: [reviewer], continues: executor, workspace: task}}
"#,
        script = script_path.display()
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    let snap = em.snapshot();
    assert_eq!(snap.nodes["executor-v2"].status, TaskStatus::Failed);
    assert!(log_dir.join("prompt-3").exists(), "first fallback ran");
    assert!(
        !log_dir.join("prompt-4").exists(),
        "a failed fallback must not be reinterpreted as another broken resume"
    );
    let fallback_notes = snap.nodes["executor-v2"]
        .turns
        .iter()
        .filter(|t| {
            t.role == Role::System && t.text.contains("session resume from 'executor' failed")
        })
        .count();
    assert_eq!(fallback_notes, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn handoff_continue_preserves_worktree_and_transfers_context_across_harness() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-handoff"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        dir.join("file.txt"),
        "base
",
    )
    .unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Zori Test",
            "-c",
            "user.email=zori-test@example.invalid",
            "commit",
            "-qm",
            "base",
        ])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());

    let failing = dir.join("fail-after-write.sh");
    std::fs::write(
        &failing,
        r#"#!/bin/sh
cat >/dev/null
printf 'partial work
' > handoff.txt
printf 'partial output
'
printf 'boom diagnostic
' >&2
exit 7
"#,
    )
    .unwrap();
    let reporter = dir.join("report-prompt.sh");
    let nudge_marker = dir.join("reporter-nudged-once");
    let retry_marker = dir.join("reporter-failed-once");
    let prompt_copy = dir.join("continuation-prompt.txt");
    std::fs::write(
        &reporter,
        format!(
            "#!/bin/sh
if test ! -f '{nudge}'; then
  cat >/dev/null
  touch '{nudge}'
  exit 0
fi
if test ! -f '{marker}'; then
  cat >/dev/null
  touch '{marker}'
  printf 'continuation partial output\\n'
  printf 'continuation boom\\n' >&2
  exit 9
fi
cat > '{copy}'
cat '{copy}'
",
            nudge = nudge_marker.display(),
            copy = prompt_copy.display(),
            marker = retry_marker.display(),
        ),
    )
    .unwrap();
    let yaml = format!(
        r#"
name: handoff-continue
cwd: {cwd}
watchdog: {{retry: 1, nudges: 1, ask: false}}
failover: {{mode: off}}
default_timeout_secs: 10
harnesses:
  writer:
    command: [sh, "{failing}"]
    prompt_via: stdin
  reporter:
    command: [sh, "{reporter}"]
    model_flag: --model
    prompt_via: stdin
    transcript_chat: true
tasks:
  - {{id: work, harness: writer, in: finish the repair}}
"#,
        cwd = dir.display(),
        failing = failing.display(),
        reporter = reporter.display(),
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "handoff-1".into(),
        flow.name.clone(),
        "handoff.yml".into(),
        Some(out_dir.clone()),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    let em = Emitter::new(state);

    tr.launch(&em, "work").await;
    let snap = em.snapshot();
    assert_eq!(
        snap.nodes["work"].status,
        TaskStatus::Failed,
        "stderr: {}",
        snap.nodes["work"].stderr
    );
    let worktree = tr.art.dirs.worktree_dir("work");
    assert_eq!(
        std::fs::read_to_string(worktree.join("handoff.txt")).unwrap(),
        "partial work
",
        "the failed attempt left partial work in the retained worktree"
    );

    let mut edited = tr.task("work").unwrap();
    edited.harness = "reporter".into();
    edited.model = Some("repair-model".into());
    tr.override_task(edited);
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "work")
            .expect("failed node can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.unwrap();

    let snap = em.snapshot();
    let node = &snap.nodes["work"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("# Zori continuation handoff"),
        "handoff brief missing: {}",
        node.output
    );
    assert!(
        node.output.contains("writer/default") && node.output.contains("reporter/repair-model"),
        "brief names the old and new harness/model pairs: {}",
        node.output
    );
    assert!(
        node.output.contains("## Why the previous agent stopped")
            && node.output.contains("class: `crash`")
            && node.output.contains("## Workspace state at handoff")
            && node.output.contains("A handoff.txt"),
        "brief v2 carries the classified cause and workspace diffstat: {}",
        node.output
    );
    assert!(
        node.output.contains("partial output") && node.output.contains("boom diagnostic"),
        "brief carries prior output and diagnostics: {}",
        node.output
    );
    assert!(
        node.output.contains("Latest prior attempt") && node.output.contains("prompt.txt"),
        "brief points at prior artifacts: {}",
        node.output
    );
    assert!(
        node.output
            .contains("Immediately preceding continuation attempt")
            && node.output.contains("continuation partial output")
            && node.output.contains("continuation boom"),
        "a watchdog retry carries the failed continuation's evidence forward: {}",
        node.output
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("handoff.txt")).unwrap(),
        "partial work
",
        "handoff continuation must not reset the existing worktree"
    );
    let delta = std::fs::read_to_string(tr.art.dirs.task_dir("work").join("delta.patch"))
        .expect("successful handoff publishes its adopted work");
    assert!(
        delta.contains("handoff.txt") && delta.contains("partial work"),
        "published delta includes the inherited partial work:
{delta}"
    );
    let manifest = tr.art.manifest.snapshot();
    assert!(
        manifest.tasks["work"]
            .attempts
            .values()
            .any(|attempt| attempt.status == "done"),
        "the retried handoff records a successful attempt: {:?}",
        manifest.tasks["work"].attempts
    );
    let handoff_attempt = manifest.tasks["work"]
        .attempts
        .values()
        .find(|attempt| attempt.details.handoff_from.is_some())
        .expect("fresh cross-pair continuation records handoff provenance");
    let handoff_from = handoff_attempt.details.handoff_from.as_ref().unwrap();
    assert_eq!(handoff_from.harness, "writer");
    assert_eq!(handoff_from.class, crate::watchdog::FailureClass::Crash);
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rerun_claim_retires_the_previous_session_before_execution() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("rerun-session-invalidation"));
    let (tr, em) = tracked_fixture(&dir).await;
    tr.run_all(&em).await;
    assert!(em.snapshot().nodes["a"].session.is_some());

    let _claim = tr
        .claim_manual(&em, "a", NodeAction::Rerun)
        .expect("settled node can be claimed for rerun");
    let node = &em.snapshot().nodes["a"];
    assert_eq!(node.status, TaskStatus::Queued);
    assert!(
        node.session.is_none(),
        "the old handle is retired at claim time, before workspace or prompt preparation"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn handoff_without_prior_workspace_initializes_worktree_and_applies_dependency_patches() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("handoff-first-workspace"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        dir.join("file.txt"),
        "base
",
    )
    .unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Zori Test",
            "-c",
            "user.email=zori-test@example.invalid",
            "commit",
            "-qm",
            "base",
        ])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());

    let producer_script = dir.join("producer.sh");
    std::fs::write(
        &producer_script,
        "#!/bin/sh
cat >/dev/null
printf 'producer edit\n' > file.txt
printf 'producer done\n'
",
    )
    .unwrap();
    let consumer_script = dir.join("consumer.sh");
    std::fs::write(
        &consumer_script,
        "#!/bin/sh
cat >/dev/null
pwd
printf '%s\n' '--file--'
cat file.txt
",
    )
    .unwrap();
    let yaml = format!(
        r#"
name: handoff-first-workspace
cwd: {cwd}
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
harnesses:
  producercli:
    command: [sh, "{producer}"]
    prompt_via: stdin
  consumercli:
    command: [sh, "{consumer}"]
    prompt_via: stdin
tasks:
  - {{id: producer, harness: producercli, cwd: {cwd}, in: write the file}}
  - {{id: consumer, harness: consumercli, cwd: {cwd}, in: inspect the file, depends_on: [producer]}}
"#,
        cwd = dir.display(),
        producer = producer_script.display(),
        consumer = consumer_script.display(),
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "handoff-first".into(),
        flow.name.clone(),
        "handoff-first.yml".into(),
        Some(out_dir.clone()),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    let em = Emitter::new(state);

    tr.launch(&em, "producer").await;
    assert_eq!(em.snapshot().nodes["producer"].status, TaskStatus::Done);

    // Stop the consumer while it is still queued: it has a terminal Stopped
    // state eligible for Continue, but no workspace provenance or started
    // attempt exists yet.
    tr.stop_node("consumer");
    tr.launch(&em, "consumer").await;
    let stopped = &em.snapshot().nodes["consumer"];
    assert_eq!(stopped.status, TaskStatus::Stopped);
    assert!(stopped.stderr.contains("stopped"), "{}", stopped.stderr);
    assert!(
        tr.art
            .manifest
            .snapshot()
            .tasks
            .get("consumer")
            .is_none_or(|entry| {
                entry
                    .attempts
                    .values()
                    .all(|attempt| attempt.cwd.is_none() && attempt.started_at.is_none())
            }),
        "fixture must not have a prior consumer workspace"
    );

    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("stopped node can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.unwrap();

    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    let worktree = tr.art.dirs.worktree_dir("consumer").canonicalize().unwrap();
    let first_line = node.output.lines().next().unwrap_or_default();
    assert_eq!(
        first_line,
        worktree.to_string_lossy(),
        "the first continuation workspace is isolated, not the source cwd; output: {}",
        node.output
    );
    assert!(
        node.output.contains(
            "--file--
producer edit"
        ),
        "dependency patches are applied when the handoff initializes the first workspace: {}",
        node.output
    );
    assert!(
        !node.output.contains(
            "--file--
base"
        ),
        "the unpatched original cwd contents must not leak into the continuation: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn patch_conflict_failure_is_not_trusted_as_a_prepared_workspace() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("patch-conflict-prep"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    // Ten lines give the two producers room for truly independent hunks: the
    // fixed second patch touches the tail while the first patch rewrites the
    // head. `git apply` does no fuzz, so even context overlap conflicts.
    std::fs::write(
        dir.join("file.txt"),
        "l1
l2
l3
l4
l5
l6
l7
l8
l9
l10
",
    )
    .unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Zori Test",
            "-c",
            "user.email=zori-test@example.invalid",
            "commit",
            "-qm",
            "base",
        ])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());

    let head_script = dir.join("head.sh");
    std::fs::write(
        &head_script,
        "#!/bin/sh
cat >/dev/null
{ printf 'HEAD-EDIT\n'; tail -n +2 file.txt; } > file.txt.new
mv file.txt.new file.txt
printf 'head done\n'
",
    )
    .unwrap();
    // The second producer starts out conflicting (same first-line rewrite) and
    // becomes compatible once the operator repairs it; the gate file stands in
    // for that correction.
    let tail_script = dir.join("tail.sh");
    std::fs::write(
        &tail_script,
        format!(
            "#!/bin/sh
cat >/dev/null
if test -f '{}'; then
    printf 'TAIL-EDIT\n' >> file.txt
else
    {{ printf 'TAIL-CONFLICT\n'; tail -n +2 file.txt; }} > file.txt.new
    mv file.txt.new file.txt
fi
printf 'tail done
'
",
            dir.join("fixed").display()
        ),
    )
    .unwrap();
    let consumer_script = dir.join("consumer.sh");
    std::fs::write(
        &consumer_script,
        "#!/bin/sh
cat >/dev/null
printf '%s
' '--file--'
cat file.txt
",
    )
    .unwrap();

    let yaml = format!(
        r#"
name: patch-conflict-prep
cwd: {cwd}
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
harnesses:
  headcli:
    command: [sh, "{head}"]
    prompt_via: stdin
  tailcli:
    command: [sh, "{tail}"]
    prompt_via: stdin
  consumercli:
    command: [sh, "{consumer}"]
    prompt_via: stdin
tasks:
  - {{id: head, harness: headcli, cwd: {cwd}, in: rewrite head}}
  - {{id: tail, harness: tailcli, cwd: {cwd}, in: rewrite tail}}
  - {{id: consumer, harness: consumercli, cwd: {cwd}, in: inspect, depends_on: [head, tail]}}
"#,
        cwd = dir.display(),
        head = head_script.display(),
        tail = tail_script.display(),
        consumer = consumer_script.display(),
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "conflict-prep".into(),
        flow.name.clone(),
        "conflict-prep.yml".into(),
        Some(out_dir.clone()),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    let em = Emitter::new(state);

    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    assert_eq!(em.snapshot().nodes["head"].status, TaskStatus::Done);
    assert_eq!(em.snapshot().nodes["tail"].status, TaskStatus::Done);
    tr.launch(&em, "consumer").await;

    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(
        node.status,
        TaskStatus::Failed,
        "the conflicting mandatory patch must fail preparation: {}",
        node.stderr
    );
    assert!(
        node.stderr.contains("patch-conflict")
            || tr.art.manifest.snapshot().tasks["consumer"]
                .attempts
                .values()
                .any(|a| a
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("patch-conflict"))),
        "the failure is the mandatory patch conflict: {}",
        node.stderr
    );
    let task_dir = tr.art.dirs.task_dir("consumer");
    let provenance: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(task_dir.join("worktree.json"))
            .expect("incomplete preparation leaves a negative record, not a missing one"),
    )
    .unwrap();
    assert_eq!(
        provenance["mode"].as_str(),
        Some("incomplete"),
        "the record must say the workspace was never prepared, so historical attempts cannot reactivate a legacy cwd resume"
    );
    assert!(
        !task_dir.join("post-deps.tree").exists(),
        "the post-dependency tree is written only after every patch applied"
    );
    let worktree_file = tr.art.dirs.worktree_dir("consumer").join("file.txt");
    if worktree_file.exists() {
        assert_eq!(
            std::fs::read_to_string(&worktree_file).unwrap(),
            "l1
l2
l3
l4
l5
l6
l7
l8
l9
l10
",
            "the partially patched worktree is rolled back to base"
        );
    }

    // Repair the upstream conflict and continue the consumer: the first
    // initialization must re-apply both patches rather than trusting the
    // partial worktree the conflict left behind.
    std::fs::write(dir.join("fixed"), "").unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    assert_eq!(em.snapshot().nodes["tail"].status, TaskStatus::Done);

    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.unwrap();

    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT"),
        "the first dependency patch is present after recovery: {}",
        node.output
    );
    assert!(
        node.output.contains("TAIL-EDIT"),
        "the repaired second patch is applied too, not skipped as if the workspace were prepared: {}",
        node.output
    );
    assert!(
        !node.output.contains("TAIL-CONFLICT"),
        "the conflicting variant never reaches the consumer: {}",
        node.output
    );
    assert!(
        task_dir.join("worktree.json").exists() && task_dir.join("post-deps.tree").exists(),
        "successful preparation records the provenance again"
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn restart_patch_conflict_after_a_successful_run_never_falls_back_to_the_original_cwd() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("patch-conflict-restart"));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        dir.join("file.txt"),
        "l1
l2
l3
l4
l5
l6
l7
l8
l9
l10
",
    )
    .unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Zori Test",
            "-c",
            "user.email=zori-test@example.invalid",
            "commit",
            "-qm",
            "base",
        ])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());

    let head_script = dir.join("head.sh");
    std::fs::write(
        &head_script,
        "#!/bin/sh
cat >/dev/null
{ printf 'HEAD-EDIT\n'; tail -n +2 file.txt; } > file.txt.new
mv file.txt.new file.txt
printf 'head done\n'
",
    )
    .unwrap();
    let tail_script = dir.join("tail.sh");
    std::fs::write(
        &tail_script,
        format!(
            "#!/bin/sh
cat >/dev/null
if test -f '{}'; then
    {{ printf 'TAIL-CONFLICT\n'; tail -n +2 file.txt; }} > file.txt.new
    mv file.txt.new file.txt
else
    printf 'TAIL-EDIT\n' >> file.txt
fi
printf 'tail done\n'
",
            dir.join("conflict").display()
        ),
    )
    .unwrap();
    let consumer_script = dir.join("consumer.sh");
    std::fs::write(
        &consumer_script,
        "#!/bin/sh
cat >/dev/null
pwd
printf '%s
' '--file--'
cat file.txt
",
    )
    .unwrap();

    let yaml = format!(
        r#"
name: patch-conflict-restart
cwd: {cwd}
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
harnesses:
  headcli:
    command: [sh, "{head}"]
    prompt_via: stdin
  tailcli:
    command: [sh, "{tail}"]
    prompt_via: stdin
  consumercli:
    command: [sh, "{consumer}"]
    prompt_via: stdin
tasks:
  - {{id: head, harness: headcli, cwd: {cwd}, in: rewrite head}}
  - {{id: tail, harness: tailcli, cwd: {cwd}, in: rewrite tail}}
  - {{id: consumer, harness: consumercli, cwd: {cwd}, in: inspect, depends_on: [head, tail]}}
"#,
        cwd = dir.display(),
        head = head_script.display(),
        tail = tail_script.display(),
        consumer = consumer_script.display(),
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let plan = plan(&flow).unwrap();
    let out_dir = dir.join("run");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "conflict-restart".into(),
        flow.name.clone(),
        "conflict-restart.yml".into(),
        Some(out_dir.clone()),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    let em = Emitter::new(state);

    // A fully successful first pass: the consumer prepares a worktree, carries
    // both patches and records started attempts in the manifest.
    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);
    assert!(
        em.snapshot().nodes["consumer"].output.contains("TAIL-EDIT"),
        "fixture sanity: the clean first pass applies both patches"
    );

    // The upstream correction now conflicts. The restart's re-initialization
    // resets the consumer worktree and dies on the mandatory patch.
    std::fs::write(dir.join("conflict"), "").unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    assert_eq!(em.snapshot().nodes["tail"].status, TaskStatus::Done);
    let _ = tr.rerun(&em, "consumer").await;
    assert_eq!(
        em.snapshot().nodes["consumer"].status,
        TaskStatus::Failed,
        "the restart fails on the mandatory patch conflict"
    );

    // The continue must re-attempt preparation — and fail again on the same
    // conflict — instead of reading the historical successful attempts as a
    // legacy workspace and completing inside the operator's repository.
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued")
    };
    let _ = tr.continue_claimed(&em, claim, prior).await;
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(
        node.status,
        TaskStatus::Failed,
        "the unresolved conflict must fail preparation again, never complete in the original cwd: {}",
        node.stderr
    );
    let conflicted = tr.art.manifest.snapshot().tasks["consumer"]
        .attempts
        .values()
        .any(|a| {
            a.error
                .as_deref()
                .is_some_and(|e| e.contains("patch-conflict"))
        });
    assert!(
        conflicted,
        "the failure is the re-attempted patch application"
    );
    // Before the fix this continuation completed `done` in the operator's
    // repository: the historical successful attempts masked the failed
    // re-preparation and reactivated the legacy original-cwd resume.

    // Once upstream is repaired, the reinitialized continuation really carries
    // both patches inside an isolated worktree.
    std::fs::remove_file(dir.join("conflict")).unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued again")
    };
    tr.continue_claimed(&em, claim, prior).await.ok();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    let worktree = tr.art.dirs.worktree_dir("consumer").canonicalize().unwrap();
    assert_eq!(
        node.output.lines().next().unwrap_or_default(),
        worktree.to_string_lossy(),
        "the recovered continuation executes inside the isolated worktree: {}",
        node.output
    );
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "both mandatory patches are applied after recovery: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Build the two-producer/consumer fixture shared by the workspace-trust
/// regression tests: head rewrites line 1, tail appends a line, consumer
/// prints pwd and the file.
fn patch_chain_fixture(dir: &std::path::Path) -> Flow {
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        dir.join("file.txt"),
        "l1\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    )
    .unwrap();
    std::fs::write(dir.join(".gitignore"), "*.local\n").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "file.txt", ".gitignore"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Zori Test",
            "-c",
            "user.email=zori-test@example.invalid",
            "commit",
            "-qm",
            "base",
        ])
        .current_dir(dir)
        .status()
        .unwrap()
        .success());

    let head_script = dir.join("head.sh");
    std::fs::write(
        &head_script,
        "#!/bin/sh
cat >/dev/null
{ printf 'HEAD-EDIT\\n'; tail -n +2 file.txt; } > file.txt.new
mv file.txt.new file.txt
printf 'head done\\n'
",
    )
    .unwrap();
    let tail_script = dir.join("tail.sh");
    std::fs::write(
        &tail_script,
        format!(
            "#!/bin/sh
cat >/dev/null
if test -f '{}'; then
    {{ printf 'TAIL-CONFLICT\\n'; tail -n +2 file.txt; }} > file.txt.new
    mv file.txt.new file.txt
else
    printf 'TAIL-EDIT\\n' >> file.txt
fi
printf 'tail done\\n'
",
            dir.join("conflict").display()
        ),
    )
    .unwrap();
    let consumer_script = dir.join("consumer.sh");
    std::fs::write(
        &consumer_script,
        "#!/bin/sh
cat >/dev/null
pwd
printf '%s\n' '--file--'
cat file.txt
",
    )
    .unwrap();

    let yaml = format!(
        r#"
name: patch-chain-trust
cwd: {cwd}
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
harnesses:
  headcli:
    command: [sh, "{head}"]
    prompt_via: stdin
  tailcli:
    command: [sh, "{tail}"]
    prompt_via: stdin
  consumercli:
    command: [sh, "{consumer}"]
    prompt_via: stdin
tasks:
  - {{id: head, harness: headcli, cwd: {cwd}, in: rewrite head}}
  - {{id: tail, harness: tailcli, cwd: {cwd}, in: rewrite tail}}
  - {{id: consumer, harness: consumercli, cwd: {cwd}, workspace: worktree, in: inspect, depends_on: [head, tail]}}
"#,
        cwd = dir.display(),
        head = head_script.display(),
        tail = tail_script.display(),
        consumer = consumer_script.display(),
    );
    serde_yaml::from_str(&yaml).unwrap()
}

fn patch_chain_run(dir: &std::path::Path, flow: &Flow) -> (TrackedRun, std::sync::Arc<Emitter>) {
    let plan = plan(flow).unwrap();
    let out_dir = dir.join("run");
    let tr = TrackedRun::new(
        flow.clone(),
        plan.clone(),
        &[],
        out_dir.clone(),
        dir.join("sessions"),
    )
    .unwrap();
    let state = RunState::new(
        "patch-chain-trust".into(),
        flow.name.clone(),
        "patch-chain-trust.yml".into(),
        Some(out_dir),
        plan.levels.clone(),
        &flow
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
            .collect::<Vec<_>>(),
    );
    let em = Emitter::new(state);
    (tr, std::sync::Arc::new(em))
}

#[tokio::test]
async fn continue_rebuilds_a_v074_workspace_whose_record_outlived_its_preparation() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("legacy-record-trust"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = patch_chain_run(&dir, &flow);

    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);
    assert!(em.snapshot().nodes["consumer"].output.contains("TAIL-EDIT"));

    // Damage the run exactly the way v0.7.4 left conflicted workspaces: the
    // allocation-time `worktree.json` says "worktree", no post-dependency
    // tree was ever written, and the checkout carries only the patches that
    // applied before the conflict — here the first of the two mandatory
    // ones.
    let task_dir = tr.art.dirs.task_dir("consumer");
    std::fs::remove_file(task_dir.join("post-deps.tree")).unwrap();
    let worktree = tr.art.dirs.worktree_dir("consumer");
    let base = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .current_dir(&dir)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    let base = base.trim();
    assert!(std::process::Command::new("git")
        .args(["reset", "--hard", base])
        .current_dir(&worktree)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args(["clean", "-fdx"])
        .current_dir(&worktree)
        .status()
        .unwrap()
        .success());
    std::fs::write(
        worktree.join("file.txt"),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    )
    .unwrap();

    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("done node can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.ok();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "the uncorroborated record must not skip the mandatory patches — \
         before the fix the continuation trusted it and finished with only \
         the first of the two: {}",
        node.output
    );
    assert!(
        task_dir.join("post-deps.tree").exists(),
        "the re-initialization re-applied the patches and rewrote the evidence"
    );
    let worktree = tr.art.dirs.worktree_dir("consumer").canonicalize().unwrap();
    assert_eq!(
        node.output.lines().next().unwrap_or_default(),
        worktree.to_string_lossy(),
        "the continuation still executes inside the isolated worktree: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn interrupted_repreparation_stamps_incomplete_before_touching_the_checkout() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("preparation-writeahead"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = patch_chain_run(&dir, &flow);

    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);

    // Clobber the checkout with a plain directory, so the re-initialization
    // dies inside `prepare` itself — before any patch handling. Only the
    // write-ahead stamp can record that the workspace is no longer prepared:
    // nothing downstream of the failure rewrites the provenance.
    let worktree = tr.art.dirs.worktree_dir("consumer");
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    std::fs::remove_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::write(worktree.join("stray"), "not a checkout").unwrap();

    let _ = tr.rerun(&em, "consumer").await;
    assert_eq!(
        em.snapshot().nodes["consumer"].status,
        TaskStatus::Failed,
        "the clobbered checkout fails the re-initialization"
    );
    let provenance: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(tr.art.dirs.task_dir("consumer").join("worktree.json"))
            .expect("the write-ahead stamp leaves a record"),
    )
    .unwrap();
    assert_eq!(
        provenance["mode"].as_str(),
        Some("incomplete"),
        "a preparation that dies before the patch stage must not leave the \
         stale fully-prepared record behind"
    );

    // Clearing the debris lets the next continuation initialize a fresh
    // worktree instead of erroring out behind a trusted-but-dead record.
    std::fs::remove_dir_all(&worktree).unwrap();
    assert!(std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.ok();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "the recovered continuation carries both mandatory patches: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn continue_of_a_v074_run_rebuilds_the_workspace_when_the_last_preparation_failed() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("legacy-stale-tree"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = patch_chain_run(&dir, &flow);

    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);

    // Capture the healthy provenance exactly as v0.7.4 would have left it:
    // written at allocation time, corroborated by the post-dependency tree of
    // the successful preparation.
    let task_dir = tr.art.dirs.task_dir("consumer");
    let stale_provenance = std::fs::read(task_dir.join("worktree.json")).unwrap();
    let stale_tree = std::fs::read(task_dir.join("post-deps.tree")).unwrap();

    // The upstream correction starts conflicting, and the consumer's restart
    // dies on the mandatory patch — in v0.7.4 this left BOTH stale records
    // behind, because nothing rewrote or removed them on the failure path.
    std::fs::write(dir.join("conflict"), "").unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let _ = tr.rerun(&em, "consumer").await;
    assert_eq!(
        em.snapshot().nodes["consumer"].status,
        TaskStatus::Failed,
        "the restart fails on the mandatory patch conflict"
    );

    // Reconstruct the exact v0.7.4 damage on disk: the current version's
    // negative record and cleanup are undone, the stale allocation-time
    // provenance and the stale tree are back, and the checkout carries only
    // the first of the two mandatory patches. The manifest's record of the
    // failed preparation is genuine — it is written the same way in every
    // version, and it is the only truthful evidence left.
    std::fs::write(task_dir.join("worktree.json"), &stale_provenance).unwrap();
    std::fs::write(task_dir.join("post-deps.tree"), &stale_tree).unwrap();
    let worktree = tr.art.dirs.worktree_dir("consumer");
    std::fs::write(
        worktree.join("file.txt"),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    )
    .unwrap();

    // The continue must re-attempt preparation — failing again on the
    // unresolved conflict — instead of trusting the stale corroborated
    // records and completing with a subset of the mandatory patches.
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued")
    };
    let _ = tr.continue_claimed(&em, claim, prior).await;
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(
        node.status,
        TaskStatus::Failed,
        "the recorded failure of the latest preparation must disqualify the \
         stale records — before the fix this continuation completed done in \
         the partially patched checkout: {}",
        node.stderr
    );
    assert!(
        tr.art.manifest.snapshot().tasks["consumer"]
            .attempts
            .values()
            .any(|a| a
                .error
                .as_deref()
                .is_some_and(|e| e.contains("patch-conflict"))),
        "the failure is the re-attempted patch application"
    );

    // Once upstream is repaired, the reinitialized continuation carries both
    // mandatory patches inside the isolated worktree again.
    std::fs::remove_file(dir.join("conflict")).unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued again")
    };
    tr.continue_claimed(&em, claim, prior).await.ok();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "both mandatory patches are applied after recovery: {}",
        node.output
    );
    let worktree = tr.art.dirs.worktree_dir("consumer").canonicalize().unwrap();
    assert_eq!(
        node.output.lines().next().unwrap_or_default(),
        worktree.to_string_lossy(),
        "the recovered continuation executes inside the isolated worktree: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn continue_after_a_same_second_failure_and_recovery_keeps_the_prepared_workspace() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("same-second-recovery"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = patch_chain_run(&dir, &flow);

    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);

    // A conflicted restart fails the preparation, then the upstream repair
    // lets the very next continue recover the workspace. In this fast
    // fixture the failure and the recovery land in the same second — the
    // ordering must still prefer the recovery, because it is genuinely
    // later, or the continue after it will reinitialize a healthy workspace.
    std::fs::write(dir.join("conflict"), "").unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let _ = tr.rerun(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Failed);
    std::fs::remove_file(dir.join("conflict")).unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.ok();
    assert_eq!(
        em.snapshot().nodes["consumer"].status,
        TaskStatus::Done,
        "the recovery prepares the workspace again"
    );

    // An ignored file the worktree accumulates after a successful
    // preparation — a local cache, a credentials stub, a build artifact — is
    // invisible to every backup mechanism: `git clean -fdx` deletes it and
    // the before-reset archive never carries it.
    let worktree = tr.art.dirs.worktree_dir("consumer");
    std::fs::write(worktree.join("cache.local"), "expensive local state\n").unwrap();

    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("done node can be continued")
    };
    tr.continue_claimed(&em, claim, prior).await.ok();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert_eq!(
        std::fs::read_to_string(worktree.join("cache.local"))
            .ok()
            .as_deref(),
        Some("expensive local state\n"),
        "the stale same-second failure must not flip the recovered workspace \
         into reinitialization — before the fix the continue reset and \
         cleaned it away"
    );
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "the reused workspace still carries both patches: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn continue_of_a_v074_same_second_failure_run_orders_legacy_attempts_by_artifact_evidence() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("legacy-same-second"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = patch_chain_run(&dir, &flow);

    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);

    // The reviewer's reproduction on a real v0.7.4 run: r0 completes done
    // with both patches, the conflicted restart r0-2 dies on the mandatory
    // patch inside the SAME second — and v0.7.4 records carry no insertion
    // sequence, so the journal alone cannot order the two.
    let task_dir = tr.art.dirs.task_dir("consumer");
    let stale_provenance = std::fs::read(task_dir.join("worktree.json")).unwrap();
    let stale_tree = std::fs::read(task_dir.join("post-deps.tree")).unwrap();
    std::fs::write(dir.join("conflict"), "").unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let _ = tr.rerun(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Failed);

    // Reconstruct the exact v0.7.4 damage: both stale corroborated records
    // are back, the checkout carries only the first of the two mandatory
    // patches, and the failure's artifacts are the newest timeline evidence
    // (the rewrite keeps the genuine error text — the point is only the
    // directory's modification time, which a fast fixture could otherwise
    // tie inside one kernel clock tick).
    std::fs::write(task_dir.join("worktree.json"), &stale_provenance).unwrap();
    std::fs::write(task_dir.join("post-deps.tree"), &stale_tree).unwrap();
    let worktree = tr.art.dirs.worktree_dir("consumer");
    std::fs::write(
        worktree.join("file.txt"),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    )
    .unwrap();
    let failed_dir = tr.art.dirs.attempt_dir("consumer", "r0-2");
    let err = std::fs::read_to_string(failed_dir.join("err.txt")).unwrap();
    std::fs::write(failed_dir.join("err.txt"), err).unwrap();

    // Downgrade the journal to the v0.7.4 shape: no insertion sequence
    // anywhere, and the success's and the failure's `ended_at` in one second.
    let manifest_path = tr.art.dirs.manifest_path();
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    for entry in manifest["tasks"].as_object_mut().unwrap().values_mut() {
        for attempt in entry["attempts"].as_object_mut().unwrap().values_mut() {
            attempt.as_object_mut().unwrap().remove("seq");
        }
    }
    let consumer = manifest["tasks"]["consumer"]["attempts"]
        .as_object()
        .unwrap();
    let ended = consumer["r0-2"]["ended_at"].clone();
    manifest["tasks"]["consumer"]["attempts"]["r0"]["ended_at"] = ended;
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    // Simulate the upgrade: the state persists, the process restarts, and the
    // new version adopts the legacy journal from disk.
    let state = em.snapshot();
    drop(em);
    drop(tr);
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(
        flow.clone(),
        plan,
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    let em = Emitter::new(state);

    // The artifact timeline proves the failure is genuinely later than the
    // success, so the continue must re-attempt preparation — and fail on the
    // still-unresolved conflict — instead of trusting the stale corroborated
    // records and completing with a subset of the mandatory patches. Before
    // the fix the legacy tie preferred the older success and the continue
    // completed done with only the first patch applied.
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued")
    };
    let _ = tr.continue_claimed(&em, claim, prior).await;
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(
        node.status,
        TaskStatus::Failed,
        "the legacy same-second tie must resolve toward the genuinely later          failure — before the fix this continuation completed done in the          partially patched checkout: {}",
        node.stderr
    );
    assert!(
        tr.art.manifest.snapshot().tasks["consumer"]
            .attempts
            .values()
            .any(|a| a
                .error
                .as_deref()
                .is_some_and(|e| e.contains("patch-conflict"))),
        "the failure is the re-attempted patch application"
    );

    // Once upstream is repaired, the reinitialized continuation carries both
    // mandatory patches inside the isolated worktree again.
    std::fs::remove_file(dir.join("conflict")).unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued again")
    };
    tr.continue_claimed(&em, claim, prior).await.ok();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "both mandatory patches are applied after recovery: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn continue_of_an_unorderable_v074_journal_is_refused_without_touching_the_checkout() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("legacy-unorderable"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = patch_chain_run(&dir, &flow);

    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);

    // Same v0.7.4 shape as the ordering test — same-second success and
    // preparation failure — except this time the artifact timeline cannot
    // separate them either: fast scripted failure/recovery sequences land
    // inside one kernel clock tick, so both attempt directories share one
    // modification time (simulated by stamping both to one instant). No
    // reliable metadata can order the journal at all.
    let task_dir = tr.art.dirs.task_dir("consumer");
    let stale_provenance = std::fs::read(task_dir.join("worktree.json")).unwrap();
    let stale_tree = std::fs::read(task_dir.join("post-deps.tree")).unwrap();
    std::fs::write(dir.join("conflict"), "").unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let _ = tr.rerun(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Failed);
    std::fs::write(task_dir.join("worktree.json"), &stale_provenance).unwrap();
    std::fs::write(task_dir.join("post-deps.tree"), &stale_tree).unwrap();
    let worktree = tr.art.dirs.worktree_dir("consumer");
    std::fs::write(
        worktree.join("file.txt"),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    )
    .unwrap();
    for nonce in ["r0", "r0-2"] {
        let status = std::process::Command::new("touch")
            .args([
                "-t",
                "202009131226.40",
                &tr.art.dirs.attempt_dir("consumer", nonce).to_string_lossy(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "touch the attempt dirs to one instant");
    }
    let manifest_path = tr.art.dirs.manifest_path();
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    for entry in manifest["tasks"].as_object_mut().unwrap().values_mut() {
        for attempt in entry["attempts"].as_object_mut().unwrap().values_mut() {
            attempt.as_object_mut().unwrap().remove("seq");
        }
    }
    let consumer = manifest["tasks"]["consumer"]["attempts"]
        .as_object()
        .unwrap();
    let ended = consumer["r0-2"]["ended_at"].clone();
    manifest["tasks"]["consumer"]["attempts"]["r0"]["ended_at"] = ended;
    std::fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();

    let state = em.snapshot();
    drop(em);
    drop(tr);
    let plan = plan(&flow).unwrap();
    let tr = TrackedRun::new(
        flow.clone(),
        plan,
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    let em = Emitter::new(state);

    // Genuinely unordered evidence: the continuation is refused BEFORE the
    // workspace layer touches anything — trusting could run on a subset of
    // the mandatory patches, rebuilding could wipe a healthy workspace.
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued")
    };
    let _ = tr.continue_claimed(&em, claim, prior).await;
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Failed);
    assert!(
        tr.art.manifest.snapshot().tasks["consumer"]
            .attempts
            .values()
            .any(|a| a
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("workspace-ambiguous"))),
        "the refusal names the ambiguity: {:?}",
        tr.art.manifest.snapshot().tasks["consumer"]
            .attempts
            .values()
            .filter_map(|a| a.error.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("file.txt")).unwrap(),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
        "the checkout is preserved exactly as the refusal found it"
    );

    // The refusal must not poison the journal: its own failed-attempt record
    // never started preparing, so a repeated continue is refused again rather
    // than reinitializing the checkout the first refusal preserved.
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(&em, "consumer")
            .expect("failed node can be continued again")
    };
    let _ = tr.continue_claimed(&em, claim, prior).await;
    let snap = tr.art.manifest.snapshot();
    let refusals = snap.tasks["consumer"]
        .attempts
        .values()
        .filter(|a| {
            a.error
                .as_deref()
                .is_some_and(|e| e.starts_with("workspace-ambiguous"))
        })
        .count();
    assert_eq!(refusals, 2, "the second continue is refused again");
    assert_eq!(
        snap.tasks["consumer"]
            .attempts
            .values()
            .filter(|a| a
                .error
                .as_deref()
                .is_some_and(|e| e.contains("patch-conflict")))
            .count(),
        1,
        "the only patch-conflict record is the original v0.7.4 failure — no          reinitialization ever ran while the journal stayed ambiguous"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("file.txt")).unwrap(),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
        "the checkout is still preserved after the repeated refusal"
    );

    // The documented escape: the operator repairs upstream and deliberately
    // reruns, reinitializing the workspace on purpose.
    std::fs::remove_file(dir.join("conflict")).unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    tr.rerun(&em, "consumer").await.unwrap();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "the deliberate rerun reinitializes with both mandatory patches: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Strip every insertion sequence and align the consumer's success and
/// failure records to one `ended_at` second — the exact shape a v0.7.4
/// journal has after the fast conflicted-restart sequence.
fn downgrade_journal_to_v074(manifest_path: &std::path::Path) {
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(manifest_path).unwrap()).unwrap();
    for entry in manifest["tasks"].as_object_mut().unwrap().values_mut() {
        for attempt in entry["attempts"].as_object_mut().unwrap().values_mut() {
            attempt.as_object_mut().unwrap().remove("seq");
        }
    }
    let consumer = manifest["tasks"]["consumer"]["attempts"]
        .as_object()
        .unwrap();
    let ended = consumer["r0-2"]["ended_at"].clone();
    manifest["tasks"]["consumer"]["attempts"]["r0"]["ended_at"] = ended;
    std::fs::write(
        manifest_path,
        serde_json::to_string_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

/// Simulate the upgrade: the run state persists, the process restarts, and
/// the new version adopts the legacy journal from disk.
fn adopt_upgraded_run(
    dir: &std::path::Path,
    flow: &Flow,
    state: RunState,
) -> (TrackedRun, Emitter) {
    let plan = plan(flow).unwrap();
    let tr = TrackedRun::new(
        flow.clone(),
        plan,
        &[],
        dir.join("run"),
        dir.join("sessions"),
    )
    .unwrap();
    (tr, Emitter::new(state))
}

/// Drive the patch chain into the exact v0.7.4 damage shape: consumer done
/// with both patches, conflicted restart dead on the mandatory patch, both
/// stale corroborated records back in place, the checkout carrying only the
/// first patch — and the journal downgraded to the sequence-less,
/// single-second v0.7.4 form.
async fn conflicted_v074_journal(
    dir: &std::path::Path,
    flow: &Flow,
) -> (TrackedRun, std::sync::Arc<Emitter>) {
    let (tr, em) = patch_chain_run(dir, flow);
    tr.launch(&em, "head").await;
    tr.launch(&em, "tail").await;
    tr.launch(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Done);
    let task_dir = tr.art.dirs.task_dir("consumer");
    let stale_provenance = std::fs::read(task_dir.join("worktree.json")).unwrap();
    let stale_tree = std::fs::read(task_dir.join("post-deps.tree")).unwrap();
    std::fs::write(dir.join("conflict"), "").unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    let _ = tr.rerun(&em, "consumer").await;
    assert_eq!(em.snapshot().nodes["consumer"].status, TaskStatus::Failed);
    std::fs::write(task_dir.join("worktree.json"), &stale_provenance).unwrap();
    std::fs::write(task_dir.join("post-deps.tree"), &stale_tree).unwrap();
    std::fs::write(
        tr.art.dirs.worktree_dir("consumer").join("file.txt"),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
    )
    .unwrap();
    downgrade_journal_to_v074(&tr.art.dirs.manifest_path());
    (tr, em)
}

async fn continue_once(tr: &TrackedRun, em: &Emitter) {
    let (claim, prior) = {
        let _admission = tr.lock_graph();
        tr.claim_manual_continue_locked(em, "consumer")
            .expect("failed node can be continued")
    };
    let _ = tr.continue_claimed(em, claim, prior).await;
}

#[tokio::test]
async fn continue_of_a_v074_journal_with_a_lost_failure_dir_is_refused_with_the_checkout_intact() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("legacy-partial-evidence"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = conflicted_v074_journal(&dir, &flow).await;

    // The reviewer's first archive shape: the journal and the successful
    // attempt's directory survive, the failed preparation's directory is
    // gone. The surviving mtime says when the SUCCESS ended — nothing about
    // the failure, which may well be the later attempt.
    std::fs::remove_dir_all(tr.art.dirs.attempt_dir("consumer", "r0-2")).unwrap();
    let state = em.snapshot();
    drop(em);
    drop(tr);
    let (tr, em) = adopt_upgraded_run(&dir, &flow, state);

    continue_once(&tr, &em).await;
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(
        node.status,
        TaskStatus::Failed,
        "incomplete ordering evidence must refuse the continuation — before          the fix the surviving success evidence outranked the unevidenced          failure and the continue completed done in the partially patched          checkout"
    );
    assert!(
        tr.art.manifest.snapshot().tasks["consumer"]
            .attempts
            .values()
            .any(|a| a
                .error
                .as_deref()
                .is_some_and(|e| e.starts_with("workspace-ambiguous"))),
        "the refusal names the ambiguity"
    );
    assert_eq!(
        std::fs::read_to_string(tr.art.dirs.worktree_dir("consumer").join("file.txt")).unwrap(),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
        "the checkout is preserved exactly as the refusal found it"
    );

    std::fs::remove_file(dir.join("conflict")).unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    tr.rerun(&em, "consumer").await.unwrap();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "the deliberate rerun reinitializes with both mandatory patches: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_refusal_preserves_the_legacy_records_so_repeated_continues_keep_the_checkout() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("legacy-refusal-records"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow = patch_chain_fixture(&dir);
    let (tr, em) = conflicted_v074_journal(&dir, &flow).await;

    // The reviewer's second archive shape: both artifact directories are
    // gone. The first continuation is correctly refused — but its own record
    // must not reuse a journal nonce: the original records are the only
    // evidence the ambiguity exists at all.
    for nonce in ["r0", "r0-2"] {
        std::fs::remove_dir_all(tr.art.dirs.attempt_dir("consumer", nonce)).unwrap();
    }
    // An ignored file the worktree accumulated while it was healthy —
    // invisible to every backup mechanism.
    let worktree = tr.art.dirs.worktree_dir("consumer");
    std::fs::write(worktree.join("cache.local"), "expensive local state\n").unwrap();
    let state = em.snapshot();
    drop(em);
    drop(tr);
    let (tr, em) = adopt_upgraded_run(&dir, &flow, state);

    continue_once(&tr, &em).await;
    let snap = tr.art.manifest.snapshot();
    let consumer = &snap.tasks["consumer"];
    assert_eq!(
        consumer.attempts["r0"].status, "done",
        "the refusal's own record must not overwrite the original successful          attempt — before the fix the reused nonce destroyed it: {:?}",
        consumer.attempts.keys().collect::<Vec<_>>()
    );
    assert!(
        consumer.attempts["r0-2"]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("patch-conflict")),
        "the original failure record survives as well"
    );
    assert!(
        consumer
            .attempts
            .keys()
            .all(|nonce| nonce != "r0" || consumer.attempts.len() > 2),
        "the refusal records land on fresh nonces: {:?}",
        consumer.attempts.keys().collect::<Vec<_>>()
    );

    // The second continuation faces the same unchanged ambiguity and is
    // refused again — before the fix the overwritten journal read as
    // LatestFailure, reinitialized the checkout and `git clean -fdx` deleted
    // the ignored file.
    continue_once(&tr, &em).await;
    let snap = tr.art.manifest.snapshot();
    let refusals = snap.tasks["consumer"]
        .attempts
        .values()
        .filter(|a| {
            a.error
                .as_deref()
                .is_some_and(|e| e.starts_with("workspace-ambiguous"))
        })
        .count();
    assert_eq!(refusals, 2, "the second continue is refused again");
    assert_eq!(
        std::fs::read_to_string(worktree.join("cache.local"))
            .ok()
            .as_deref(),
        Some("expensive local state\n"),
        "the preserved checkout keeps its ignored files across both refusals"
    );
    assert_eq!(
        std::fs::read_to_string(worktree.join("file.txt")).unwrap(),
        "HEAD-EDIT\nl2\nl3\nl4\nl5\nl6\nl7\nl8\nl9\nl10\n",
        "and its exact content"
    );

    std::fs::remove_file(dir.join("conflict")).unwrap();
    tr.rerun(&em, "tail").await.unwrap();
    tr.rerun(&em, "consumer").await.unwrap();
    let node = &em.snapshot().nodes["consumer"];
    assert_eq!(node.status, TaskStatus::Done, "stderr: {}", node.stderr);
    assert!(
        node.output.contains("HEAD-EDIT") && node.output.contains("TAIL-EDIT"),
        "the deliberate rerun reinitializes with both mandatory patches: {}",
        node.output
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn autonomous_iteration_chains_worktree_delta_patches_without_conflicts() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-worktree"));
    std::fs::create_dir_all(&dir).unwrap();
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&dir)
        .status()
        .unwrap();
    assert!(init.success(), "git init failed");
    std::fs::write(dir.join("file.txt"), "base\n").unwrap();
    assert!(std::process::Command::new("git")
        .args(["add", "file.txt"])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Zori Test",
            "-c",
            "user.email=zori-test@example.invalid",
            "commit",
            "-qm",
            "base",
        ])
        .current_dir(&dir)
        .status()
        .unwrap()
        .success());

    let script_path = dir.join("writer.sh");
    std::fs::write(
        &script_path,
        r#"#!/bin/sh
set -eu
cat >/dev/null
case "$ZORI_NODE_ID" in
  executor)
    grep -q '^base$' file.txt
    printf 'v1\n' >> file.txt
    printf 'executor v1 done\n'
    ;;
  executor-v2)
    grep -q '^base$' file.txt
    grep -q '^v1$' file.txt
    printf 'v2\n' >> file.txt
    printf 'executor v2 done\n'
    ;;
  reviewer|reviewer-v2)
    printf 'review done\n'
    ;;
  deploy)
    grep -q '^base$' file.txt
    grep -q '^v1$' file.txt
    grep -q '^v2$' file.txt
    printf 'deploy sees cumulative patch\n'
    ;;
  *)
    printf 'unexpected node\n'
    exit 42
    ;;
esac
"#,
    )
    .unwrap();
    let yaml = format!(
        r#"
name: orchestrated-worktrees
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
orchestration: {{mode: autonomous, max_nodes: 8, max_depth: 2, max_review_rounds: 2}}
harnesses:
  writer:
    command: [sh, "{script}"]
    prompt_via: stdin
    transcript_chat: true
tasks:
  - {{id: executor, harness: writer, in: implement v1}}
  - {{id: deploy, harness: writer, in: deploy accepted work, depends_on: [executor]}}
"#,
        script = script_path.display()
    );
    let flow: Flow = serde_yaml::from_str(&yaml).unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;

    tr.launch(&em, "executor").await;
    assert_eq!(em.snapshot().nodes["executor"].status, TaskStatus::Done);
    let mut reviewer = tr.task("executor").unwrap();
    reviewer.id = "reviewer".into();
    reviewer.depends_on = vec!["executor".into()];
    reviewer.reviews = Some("executor".into());
    reviewer.in_field = "review executor".into();
    let spawn = tr
        .orchestrated_spawn(
            &em,
            OrchestrationCaller::Agent {
                node_id: "executor",
            },
            reviewer,
            None,
        )
        .expect("spawn reviewer");
    assert_eq!(spawn.added, vec!["reviewer"]);
    em.mutate(|st| st.nodes.get_mut("reviewer").unwrap().status = TaskStatus::Running)
        .unwrap();
    let outcome = tr
        .submit_verdict(
            &em,
            "reviewer",
            None,
            crate::state::VerdictKind::ChangesRequested,
            Some("add the missing second line".into()),
            vec![],
            None,
            OrchestrationCaller::Agent {
                node_id: "reviewer",
            },
        )
        .expect("iteration spawned");
    assert_eq!(outcome.spawned_nodes, vec!["executor-v2", "reviewer-v2"]);
    em.mutate(|st| st.nodes.get_mut("reviewer").unwrap().status = TaskStatus::Done)
        .unwrap();

    tr.launch(&em, "executor-v2").await;
    let snap = em.snapshot();
    assert_eq!(
        snap.nodes["executor-v2"].status,
        TaskStatus::Done,
        "stderr: {}",
        snap.nodes["executor-v2"].stderr
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("run/worktrees/executor/file.txt")).unwrap(),
        "base\nv1\n",
        "the first iteration worktree remains untouched"
    );
    assert_eq!(
        std::fs::read_to_string(
            dir.join("run/worktrees")
                .join(artifacts::sanitize_component("executor-v2"))
                .join("file.txt"),
        )
        .unwrap(),
        "base\nv1\nv2\n",
        "the continuation worktree starts from the v1 patch and adds v2"
    );

    tr.submit_verdict(
        &em,
        "reviewer-v2",
        None,
        crate::state::VerdictKind::Approved,
        Some("v2 satisfies the findings".into()),
        vec![],
        None,
        OrchestrationCaller::Agent {
            node_id: "reviewer-v2",
        },
    )
    .expect("approve v2");
    tr.launch(&em, "reviewer-v2").await;
    tr.launch(&em, "deploy").await;
    let snap = em.snapshot();
    assert_eq!(
        snap.nodes["deploy"].status,
        TaskStatus::Done,
        "stderr: {}",
        snap.nodes["deploy"].stderr
    );
    assert_eq!(
        snap.nodes["deploy"].output,
        "deploy sees cumulative patch\n"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("run/worktrees/deploy/file.txt")).unwrap(),
        "base\nv1\nv2\n",
        "deploy receives the ordered cumulative v1+v2 delta chain"
    );
    let _ = std::process::Command::new("git")
        .args(["worktree", "prune", "--expire", "now"])
        .current_dir(&dir)
        .status();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn review_round_limit_escalates_and_continue_resolution_unblocks() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-limit"));
    // Zero automatic fix rounds: the first changes-requested verdict goes to
    // the operator rather than creating executor-v2/reviewer-v2.
    // (The orchestration object is immutable input at boot, so build the small
    // fixture directly here.)
    let mut flow = orchestrated_echo_flow(crate::config::OrchestrationMode::Autonomous);
    flow.orchestration.as_mut().unwrap().max_review_rounds = Some(0);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    mark_done(&em, "executor", "implementation v1");
    tr.orchestrated_spawn(
        &em,
        OrchestrationCaller::Operator,
        reviewer_task("reviewer", "executor"),
        None,
    )
    .unwrap();
    let outcome = tr
        .submit_verdict(
            &em,
            "reviewer",
            None,
            crate::state::VerdictKind::ChangesRequested,
            Some("still broken".into()),
            vec![],
            None,
            OrchestrationCaller::Agent {
                node_id: "reviewer",
            },
        )
        .unwrap();
    assert!(outcome.escalated);
    assert!(outcome.added.is_empty());
    let snap = em.snapshot();
    assert!(matches!(
        snap.pending_actions[0].payload,
        crate::state::PendingActionKind::ReviewEscalation { .. }
    ));
    assert!(tr.is_held_by_orchestration(&snap, "deploy"));

    let approved = tr
        .approve_action(&em, "act-1", Some("continue_downstream"), None)
        .expect("continue downstream");
    assert!(approved.added.is_empty());
    let snap = em.snapshot();
    assert!(!snap.nodes.contains_key("executor-v2"));
    assert!(!tr.is_held_by_orchestration(&snap, "deploy"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn steering_fails_closed_until_a_terminal_journal_is_readable() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("steer-journal-read-failure"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: steer-journal-read-failure
tasks:
  - {id: a, harness: echo, in: first turn}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let _ = em.mutate_node_detail("a", |node| {
        node.session = Some(SessionRef::Echo);
        node.push_turn(crate::state::Role::Agent, "original answer");
        node.replace_output("original output".to_owned());
    });
    em.set_status("a", TaskStatus::Done);
    assert!(em.persistence_snapshot().nodes["a"].output.is_empty());

    let journal = dir.join("run/tasks/a/activity.jsonl");
    let saved = dir.join("run/tasks/a/activity.saved");
    std::fs::rename(&journal, &saved).unwrap();
    let err = tr
        .steer(&em, "a", "must not be launched", None)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("detail journal"),
        "unexpected steer error: {err:#}"
    );
    assert_eq!(
        em.persistence_snapshot().nodes["a"].status,
        TaskStatus::Done
    );
    assert!(
        !em.snapshot().nodes["a"]
            .turns
            .iter()
            .any(|turn| turn.text == "must not be launched"),
        "the unlaunched steering input is not fabricated into history"
    );

    std::fs::rename(&saved, &journal).unwrap();
    tr.steer(&em, "a", "follow up after restore", None)
        .await
        .unwrap();
    let full = em.snapshot();
    assert_eq!(full.nodes["a"].status, TaskStatus::Done);
    assert!(
        full.nodes["a"]
            .turns
            .iter()
            .any(|turn| turn.role == crate::state::Role::Human
                && turn.text == "follow up after restore"),
        "once access returns the real steer is journaled: {:?}",
        full.nodes["a"].turns
    );
    assert!(
        full.nodes["a"]
            .turns
            .iter()
            .any(|turn| turn.text == "original answer"),
        "the pre-failure history survived the temporary read error"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn graph_remove_and_readd_starts_a_new_detail_journal_generation() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("graph-node-id-reuse"));
    let flow: Flow = serde_yaml::from_str(
        r#"
name: node-id-reuse
tasks:
  - {id: a, harness: echo, in: first generation}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let _ = em.mutate_node_detail("a", |node| {
        node.push_turn(crate::state::Role::Agent, "old-turn-1");
        node.push_turn(crate::state::Role::Agent, "old-turn-2");
        node.replace_output("old-output".to_owned());
    });
    em.set_status("a", TaskStatus::Done);

    tr.apply_patch(
        &em,
        &GraphPatch {
            remove: vec!["a".into()],
            ..Default::default()
        },
    )
    .expect("terminal node can be removed");
    tr.apply_patch(
        &em,
        &GraphPatch {
            add: vec![echo_task("a", &[])],
            ..Default::default()
        },
    )
    .expect("the same id can be reintroduced as a fresh generation");
    let _ = em.mutate_node_detail("a", |node| {
        node.push_turn(crate::state::Role::Agent, "new-turn");
        node.replace_output("new-output".to_owned());
    });
    em.set_status("a", TaskStatus::Done);

    let full = em.snapshot();
    assert_eq!(full.nodes["a"].turns.len(), 1);
    assert_eq!(full.nodes["a"].turns[0].text, "new-turn");
    assert_eq!(full.nodes["a"].output, "new-output");
    let raw = std::fs::read_to_string(dir.join("run/tasks/a/activity.jsonl")).unwrap();
    assert!(raw.contains("old-turn-1"), "old evidence stays append-only");
    assert!(raw.matches(r#""op":"reset""#).count() >= 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finish_with_refresh_publishes_upstream_and_descendants_in_one_revision() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("finish-refresh-atomic"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Autonomous).await;
    mark_done(&em, "executor", "implementation v1");
    mark_done(&em, "deploy", "deployed v1");
    let claim = tr
        .claim_manual(&em, "executor", NodeAction::Rerun)
        .expect("executor can be claimed for a rerun");
    let before = em.persistence_snapshot().rev;

    tr.finish_node(&em, &claim, TaskStatus::Done, None, true);
    let snap = em.persistence_snapshot();
    assert_eq!(
        snap.rev,
        before + 1,
        "terminal upstream state and descendant invalidation share one restart boundary"
    );
    assert_eq!(snap.nodes["executor"].status, TaskStatus::Done);
    assert_eq!(snap.nodes["deploy"].status, TaskStatus::Stale);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rejecting_review_escalation_commits_status_and_diagnostic_in_one_revision() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-reject-atomic"));
    let mut flow = orchestrated_echo_flow(crate::config::OrchestrationMode::Autonomous);
    flow.orchestration.as_mut().unwrap().max_review_rounds = Some(0);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    mark_done(&em, "executor", "implementation v1");
    tr.orchestrated_spawn(
        &em,
        OrchestrationCaller::Operator,
        reviewer_task("reviewer", "executor"),
        None,
    )
    .unwrap();
    let outcome = tr
        .submit_verdict(
            &em,
            "reviewer",
            None,
            crate::state::VerdictKind::ChangesRequested,
            Some("still broken".into()),
            vec![],
            None,
            OrchestrationCaller::Agent {
                node_id: "reviewer",
            },
        )
        .unwrap();
    assert!(outcome.escalated);
    assert_eq!(em.snapshot().nodes["deploy"].status, TaskStatus::Pending);

    // Mixed held sets are possible when an earlier dependency decision already
    // skipped one downstream node. Rejecting this escalation must not overwrite
    // that node's unrelated historical diagnostic.
    em.mutate_control(|st| {
        let mut old = crate::state::TaskNode::new("held-old", "echo", None, false, vec![]);
        old.status = TaskStatus::Skipped;
        old.stderr = "skipped before this review gate".to_string();
        st.nodes.insert("held-old".to_string(), old);
        if let crate::state::PendingActionKind::ReviewEscalation {
            held_downstream, ..
        } = &mut st.pending_actions[0].payload
        {
            held_downstream.push("held-old".to_string());
        }
    });

    let before = em.snapshot().rev;
    tr.reject_action(&em, "act-1", Some("not worth another round"))
        .expect("operator rejection");
    let snap = em.snapshot();
    assert_eq!(
        snap.rev,
        before + 1,
        "action resolution, Skipped status and stderr are one published revision"
    );
    assert_eq!(
        snap.pending_actions[0].status,
        crate::state::PendingActionStatus::Rejected
    );
    assert_eq!(snap.nodes["deploy"].status, TaskStatus::Skipped);
    assert_eq!(
        snap.nodes["deploy"].stderr,
        "review gate rejected by operator"
    );
    assert_eq!(snap.nodes["held-old"].status, TaskStatus::Skipped);
    assert_eq!(
        snap.nodes["held-old"].stderr, "skipped before this review gate",
        "nodes already skipped for another reason keep their diagnostic"
    );
    let projected = serde_json::to_string(&em.persistence_snapshot()).unwrap();
    assert!(
        projected.contains("review gate rejected by operator")
            || std::fs::read_to_string(dir.join("run/tasks/deploy/activity.jsonl"))
                .unwrap()
                .contains("review gate rejected by operator"),
        "the diagnostic is durable either inline or in the node journal"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn autonomous_spawn_rejects_a_second_active_formal_reviewer_for_same_target() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-duplicate"));
    std::fs::create_dir_all(&dir).unwrap();
    let flow: Flow = serde_yaml::from_str(
        r#"
name: duplicate-reviewer
orchestration: {mode: autonomous, max_nodes: 8, max_depth: 2}
tasks:
  - {id: executor, harness: echo, in: implement}
  - {id: deploy, harness: echo, in: deploy, depends_on: [executor]}
"#,
    )
    .unwrap();
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let reviewer = |id: &str| {
        let mut task = tr.task("executor").unwrap();
        task.id = id.into();
        task.depends_on = vec!["executor".into()];
        task.reviews = Some("executor".into());
        task
    };
    tr.orchestrated_spawn(
        &em,
        OrchestrationCaller::Agent {
            node_id: "executor",
        },
        reviewer("reviewer"),
        None,
    )
    .expect("first active reviewer");
    let err = tr
        .orchestrated_spawn(
            &em,
            OrchestrationCaller::Agent {
                node_id: "executor",
            },
            reviewer("reviewer-2"),
            None,
        )
        .expect_err("second active reviewer is a conflict");
    assert!(
        err.to_string()
            .contains("active reviewer for 'executor' already exists"),
        "unexpected error: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn review_gate_nudges_once_then_escalates_missing_verdict() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-gate"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Autonomous).await;
    mark_done(&em, "executor", "implementation v1");
    tr.orchestrated_spawn(
        &em,
        OrchestrationCaller::Operator,
        reviewer_task("reviewer", "executor"),
        None,
    )
    .unwrap();
    em.mutate(|st| {
        let n = st.nodes.get_mut("reviewer").unwrap();
        n.status = TaskStatus::Done;
        n.session = Some(SessionRef::Echo);
    })
    .unwrap();
    let task = tr.task("reviewer").unwrap();
    match tr.review_gate(&em, &task, TaskStatus::Done, false) {
        super::orchestration::ReviewGate::Nudge(ExecMode::Resume(_, text)) => {
            assert!(text.contains("zori verdict approve"));
        }
        _ => panic!("first missing verdict should produce a same-session nudge"),
    }
    assert!(em.snapshot().pending_actions.is_empty());
    match tr.review_gate(&em, &task, TaskStatus::Done, true) {
        super::orchestration::ReviewGate::Escalated => {}
        _ => panic!("second missing verdict should escalate"),
    }
    let snap = em.snapshot();
    assert_eq!(snap.pending_actions.len(), 1);
    assert!(matches!(
        snap.pending_actions[0].payload,
        crate::state::PendingActionKind::ReviewEscalation { .. }
    ));
    assert!(tr.is_held_by_orchestration(&snap, "deploy"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn headless_run_hides_orchestration_actions_and_runs_static_reviewer_without_deadlock() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-headless"));
    let mut flow = orchestrated_echo_flow(crate::config::OrchestrationMode::Autonomous);
    let mut reviewer = reviewer_task("reviewer", "executor");
    reviewer.workspace = Some(Workspace::Flow);
    flow.tasks[0].workspace = Some(Workspace::Flow);
    flow.tasks[1].workspace = Some(Workspace::Flow);
    flow.tasks[1].depends_on = vec!["executor".into(), "reviewer".into()];
    flow.tasks.insert(1, reviewer);

    // Headless run (`control: None`): mirrors `zori run flow.yml`.
    let (headless_tr, headless_em) = supervised_fixture(&dir.join("headless"), flow.clone()).await;
    headless_tr.run_all(&headless_em).await;
    let snap = headless_em.snapshot();
    assert_eq!(
        snap.nodes["deploy"].status,
        TaskStatus::Done,
        "headless zori run must not deadlock downstream on an un-approvable review gate"
    );
    assert!(
        snap.pending_actions.is_empty(),
        "headless zori run must not enqueue operator-only review escalations"
    );
    let executor_prompt = std::fs::read_to_string(
        headless_tr
            .art
            .dirs
            .attempt_dir("executor", "r0")
            .join("prompt.txt"),
    )
    .unwrap();
    let reviewer_prompt = std::fs::read_to_string(
        headless_tr
            .art
            .dirs
            .attempt_dir("reviewer", "r0")
            .join("prompt.txt"),
    )
    .unwrap();
    assert!(
        executor_prompt.contains("# Zori team context")
            && executor_prompt.contains("control_plane=unavailable"),
        "headless prompt should explain unavailable control plane: {executor_prompt}"
    );
    assert!(
        !executor_prompt.contains("zori spawn --husky"),
        "headless prompt must not advertise zori spawn: {executor_prompt}"
    );
    assert!(
        !reviewer_prompt.contains("zori verdict approve"),
        "headless reviewer prompt must not advertise zori verdict: {reviewer_prompt}"
    );

    // Control-plane run (`control: Some(..)`): mirrors `zori ui`.
    let (live_tr, live_em) = supervised_fixture(&dir.join("live"), flow).await;
    let ctrl = crate::control::RunControl::new(
        "http://127.0.0.1:0".into(),
        crate::control::AgentTokenStore::new(),
    );
    let live_tr = live_tr.with_control(Some(ctrl));
    live_tr.launch(&live_em, "executor").await;
    let live_executor_prompt = std::fs::read_to_string(
        live_tr
            .art
            .dirs
            .attempt_dir("executor", "r0")
            .join("prompt.txt"),
    )
    .unwrap();
    assert!(
        live_executor_prompt.contains("zori spawn --husky"),
        "control-plane prompt should advertise zori spawn: {live_executor_prompt}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn omitted_and_manual_orchestration_preserve_v0_7_0_static_behavior() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-orch-compat"));
    for (label, orch) in [
        ("omitted", None),
        (
            "manual",
            Some(crate::config::Orchestration {
                mode: crate::config::OrchestrationMode::Manual,
                ..Default::default()
            }),
        ),
    ] {
        let mut flow = orchestrated_echo_flow(crate::config::OrchestrationMode::Manual);
        flow.orchestration = orch;
        flow.tasks[0].workspace = Some(Workspace::Flow);
        flow.tasks[1].workspace = Some(Workspace::Flow);
        let (tr, em) = supervised_fixture(&dir.join(label), flow).await;
        let ctrl = crate::control::RunControl::new(
            "http://127.0.0.1:0".into(),
            crate::control::AgentTokenStore::new(),
        );
        let tr = tr.with_control(Some(ctrl));
        tr.run_all(&em).await;
        let snap = em.snapshot();
        assert_eq!(snap.status, crate::state::RunStatus::Completed, "{label}");
        assert!(snap.pending_actions.is_empty(), "{label}");
        let prompt =
            std::fs::read_to_string(tr.art.dirs.attempt_dir("executor", "r0").join("prompt.txt"))
                .unwrap();
        assert!(
            !prompt.contains("# Zori team context"),
            "{label} without zori-team/team_context must not auto-inject team context: {prompt}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn spawn_batch_revalidates_holds_and_commits_one_reviewable_graph() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("batch-review"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Assisted).await;
    let caller = OrchestrationCaller::Agent {
        node_id: "executor",
    };
    // Forward references, multiple review targets, and a join already gated
    // transitively by both reviews. No synthetic edge should be added to it.
    let tasks = vec![
        echo_task("join", &["ship"]),
        echo_task("ship", &["author", "self"]),
        reviewer_task("followup", "qa"),
        reviewer_task("qa", "author"),
        reviewer_task("audit", "self"),
        echo_task("author", &[]),
    ];
    let queued = tr
        .orchestrated_spawn_batch(&em, caller, tasks, Some("review both".into()))
        .unwrap();
    let action = queued.action.unwrap();
    assert_eq!(
        queued.held_downstream,
        ["deploy", "followup", "join", "ship"]
    );
    let json = serde_json::to_value(&action).unwrap();
    assert_eq!(json["kind"], "spawn-batch");
    assert_eq!(json["tasks"][4]["reviews"], "executor");
    assert_eq!(json["depth"], 1);
    assert_eq!(json["requested_by"], "executor");
    let restored: crate::state::PendingAction = serde_json::from_value(json).unwrap();
    assert_eq!(restored.proposed_tasks().len(), 6);
    assert_eq!(em.snapshot().nodes.len(), 2);
    assert_eq!(em.snapshot().pending_actions.len(), 1);
    assert!(tr.is_held_by_orchestration(&em.snapshot(), "deploy"));
    for task in [echo_task("qa", &[]), reviewer_task("another", "executor")] {
        assert!(tr
            .orchestrated_spawn(&em, caller, task, None)
            .unwrap_err()
            .to_string()
            .contains("already exists"));
    }

    // A new downstream node arrives while the action is awaiting approval.
    tr.apply_patch(
        &em,
        &GraphPatch {
            add: vec![echo_task("late", &["executor"])],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tr.is_held_by_orchestration(&em.snapshot(), "late"));
    em.mutate(|st| {
        let n = st.nodes.get_mut("deploy").unwrap();
        n.status = TaskStatus::Stale;
        n.recovered_at = Some(123);
    })
    .unwrap();
    let result = tr.approve_action(&em, &action.id, None, None).unwrap();
    assert_eq!(
        result.added,
        ["join", "ship", "followup", "qa", "audit", "author"]
    );
    let snap = em.snapshot();
    for id in &result.added {
        assert_eq!(snap.nodes[id].depth, 1);
        assert_eq!(snap.nodes[id].spawned_by.as_deref(), Some("executor"));
        assert!(tr.task(id).unwrap().pos.is_some());
    }
    assert_eq!(snap.nodes["qa"].review_round, 1);
    assert_eq!(snap.nodes["author"].depends_on, Vec::<String>::new());
    assert_eq!(
        snap.nodes["ship"].depends_on,
        ["author", "executor", "qa", "audit", "followup"]
    );
    assert_eq!(snap.nodes["join"].depends_on, ["ship"]);
    assert_eq!(snap.nodes["deploy"].depends_on, ["executor", "audit"]);
    assert_eq!(snap.nodes["late"].depends_on, ["executor", "audit"]);
    let flow: Flow =
        serde_yaml::from_str(&std::fs::read_to_string(&snap.flow_path).unwrap()).unwrap();
    let pos: Vec<_> = flow.tasks.iter().filter_map(|t| t.pos).collect();
    assert!(pos.iter().enumerate().all(|(i, p)| !pos[..i].contains(p)));
    assert_eq!(
        flow.tasks
            .iter()
            .find(|t| t.id == "ship")
            .unwrap()
            .depends_on,
        snap.nodes["ship"].depends_on
    );
    mark_done(&em, "author", "initial implementation");
    let feedback = tr
        .submit_verdict(
            &em,
            "qa",
            None,
            crate::state::VerdictKind::ChangesRequested,
            Some("revise".into()),
            vec![],
            None,
            OrchestrationCaller::Agent { node_id: "qa" },
        )
        .unwrap();
    mark_done(&em, "qa", "changes requested");
    tr.orchestrated_spawn_batch(
        &em,
        OrchestrationCaller::Operator,
        vec![echo_task("after-feedback", &["author"])],
        None,
    )
    .unwrap();
    tr.approve_action(&em, &feedback.action.unwrap().id, None, None)
        .unwrap();
    assert_eq!(
        tr.task("qa-v2").unwrap().reviews.as_deref(),
        Some("author-v2")
    );
    assert!(tr
        .task("ship")
        .unwrap()
        .depends_on
        .contains(&"qa-v2".to_string()));
    assert!(tr
        .task("after-feedback")
        .unwrap()
        .depends_on
        .contains(&"qa-v2".into()));
    let followup = tr.task("followup").unwrap();
    assert_eq!(followup.reviews.as_deref(), Some("qa"));
    assert!(followup.depends_on.contains(&"qa".into()));
    assert!(followup.depends_on.contains(&"qa-v2".into()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn spawn_batch_failures_preserve_graph_budget_and_pending_decision() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("batch-fail"));
    let mut flow = orchestrated_echo_flow(crate::config::OrchestrationMode::Assisted);
    flow.orchestration.as_mut().unwrap().max_nodes = Some(5);
    flow.orchestration.as_mut().unwrap().timeout_minutes = Some(3);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let caller = OrchestrationCaller::Agent {
        node_id: "executor",
    };
    let bad_batches = [
        vec![echo_task("x", &["y"]), echo_task("y", &["x"])],
        vec![echo_task("x", &[]), echo_task("x", &[])],
        vec![echo_task("x", &[]), echo_task("deploy", &[])],
        vec![echo_task("x", &[]), echo_task("bad id", &[])],
        vec![echo_task("x", &[]), echo_task("..", &[])],
        vec![echo_task("x", &[]), echo_task("y", &["no-node"])],
        vec![
            echo_task("x", &[]),
            reviewer_task("a", "x"),
            reviewer_task("b", "x"),
        ],
        // Rewiring deploy behind a reviewer which itself needs deploy is cyclic.
        vec![Task {
            depends_on: vec!["self".into(), "deploy".into()],
            allow_missing: vec![],
            failover: None,
            ..reviewer_task("r", "self")
        }],
        vec![Task {
            depends_on: vec![],
            allow_missing: vec![],
            failover: None,
            ..reviewer_task("r", "self")
        }],
    ];
    for tasks in bad_batches {
        assert!(tr
            .orchestrated_spawn_batch(&em, caller, tasks, None)
            .is_err());
        assert!(em.snapshot().pending_actions.is_empty());
        assert_eq!(tr.tasks().len(), 2);
    }
    let tasks = vec![echo_task("x", &[]), reviewer_task("r", "self")];
    let action = tr
        .orchestrated_spawn_batch(&em, caller, tasks, None)
        .unwrap()
        .action
        .unwrap();
    assert!(tr
        .orchestrated_spawn_batch(
            &em,
            caller,
            vec![echo_task("z", &[]), echo_task("w", &[])],
            None
        )
        .unwrap_err()
        .to_string()
        .contains("max_nodes"));
    let created = em.snapshot().created_at;
    em.mutate(|st| st.created_at = 0).unwrap();
    assert!(tr
        .approve_action(&em, &action.id, None, None)
        .unwrap_err()
        .to_string()
        .contains("timeout"));
    em.mutate(|st| st.created_at = created).unwrap();
    // Persistence failure is recoverable without a partial in-memory commit.
    let path = dir.join("run/flow.yml");
    std::fs::create_dir(&path).unwrap();
    assert!(tr
        .approve_action(&em, &action.id, None, None)
        .unwrap_err()
        .to_string()
        .contains("persisting"));
    assert!(em.snapshot().pending_actions[0].is_pending());
    assert_eq!(tr.tasks().len(), 2);
    std::fs::remove_dir(path).unwrap();
    // An operator graph edit can invalidate a previously valid reference.
    tr.apply_patch(
        &em,
        &GraphPatch {
            remove: vec!["executor".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tr.approve_action(&em, &action.id, None, None).is_err());
    assert!(em.snapshot().pending_actions[0].is_pending());
    assert!(tr.task("x").is_none());
    tr.reject_action(&em, &action.id, None).unwrap();
    assert!(!tr.is_held_by_orchestration(&em.snapshot(), "deploy"));
    assert_eq!(em.snapshot().nodes.len(), 1);
    tr.orchestrated_spawn_batch(
        &em,
        OrchestrationCaller::Agent { node_id: "deploy" },
        vec![echo_task("x", &[])],
        None,
    )
    .expect("rejection releases reservations");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn spawn_batch_allows_reviewer_depending_on_its_own_inputs() {
    // implement -> test (depends on implement) -> review (depends on implement
    // AND test, formally reviews implement). `test` is an *input* to the review,
    // not a downstream consumer, so it must not be rewired behind the reviewer
    // and must not trip the cyclic-review guard.
    let dir = std::env::temp_dir().join(artifacts::new_run_id("batch-review-input"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Autonomous).await;
    let caller = OrchestrationCaller::Agent {
        node_id: "executor",
    };
    let mut review = reviewer_task("review", "implement");
    review.depends_on = vec!["implement".into(), "test".into()];
    let tasks = vec![
        echo_task("implement", &[]),
        echo_task("test", &["implement"]),
        review,
    ];
    let queued = tr
        .orchestrated_spawn_batch(&em, caller, tasks, Some("implement, test, review".into()))
        .expect("reviewer may depend on its own review inputs");
    assert!(queued.action.is_none(), "autonomous commits immediately");
    assert_eq!(queued.added, ["implement", "test", "review"]);
    assert!(
        !queued.held_downstream.contains(&"test".to_string()),
        "a review input must not be gated behind the reviewer: {:?}",
        queued.held_downstream
    );
    let snap = em.snapshot();
    assert_eq!(snap.nodes["review"].reviews.as_deref(), Some("implement"));
    let review_deps = &snap.nodes["review"].depends_on;
    assert!(review_deps.contains(&"implement".to_string()));
    assert!(review_deps.contains(&"test".to_string()));
    assert_eq!(
        snap.nodes["test"].depends_on,
        ["implement".to_string()],
        "test must run before the reviewer, not be rewired behind it"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn spawn_batch_rejects_node_named_self() {
    // 'self' is the reserved alias for the caller, so a node literally named
    // 'self' could never be referenced by that alias and must be refused.
    let dir = std::env::temp_dir().join(artifacts::new_run_id("batch-self-name"));
    let (tr, em) = orchestration_fixture(&dir, crate::config::OrchestrationMode::Autonomous).await;
    let caller = OrchestrationCaller::Agent {
        node_id: "executor",
    };
    let err = tr
        .orchestrated_spawn_batch(&em, caller, vec![echo_task("self", &[])], None)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("'self'"),
        "node named 'self' must be refused, got: {err}"
    );
    assert!(em.snapshot().pending_actions.is_empty());
    assert_eq!(tr.tasks().len(), 2, "rejected spawn adds no node");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Fake Claude CLI used by failover integration tests. `bad` and `also-bad`
/// emit the real shape of a provider-quota refusal until the recovery marker
/// exists; `good` emits a minimal successful stream-json transcript.
const FAKE_FAILOVER_CLAUDE: &str = r#"
model=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --model) model="$2"; shift 2 ;;
        *) shift ;;
    esac
done
if [ -n "$ZORI_FAILOVER_PROMPT_LOG" ]; then
    cat >> "$ZORI_FAILOVER_PROMPT_LOG"
else
    cat >/dev/null 2>&1 || true
fi
if [ "$ZORI_FAILOVER_PATCH" = 1 ]; then
    echo "patch-conflict applying inherited workspace changes" >&2
    exit 1
fi
case "$model" in
    bad|also-bad)
        if [ ! -f "$ZORI_FAILOVER_RECOVER" ]; then
            echo "Usage limit reached. Your usage limit will reset at 18:00 UTC." >&2
            exit 1
        fi
        ;;
esac
sid="sid-${model:-none}"
printf '{"type":"system","subtype":"init","session_id":"%s","model":"%s"}\n' "$sid" "$model"
printf '{"type":"result","subtype":"success","session_id":"%s","is_error":false,"result":"fallback-%s"}\n' "$sid" "$model"
"#;

fn failover_flow(
    dir: &std::path::Path,
    mode: crate::config::FailoverMode,
    candidates: &[&str],
    max_handoffs: u32,
) -> Flow {
    let mut a = echo_task("a", &[]);
    a.harness = "claude".into();
    a.model = Some("bad".into());
    a.in_field = "do the original task".into();
    a.env.insert(
        "ZORI_FAILOVER_RECOVER".into(),
        dir.join("recover-marker").display().to_string(),
    );
    a.env.insert(
        "ZORI_FAILOVER_PROMPT_LOG".into(),
        dir.join("prompts.log").display().to_string(),
    );
    let mut harnesses = BTreeMap::new();
    harnesses.insert(
        "claude".into(),
        crate::config::HarnessOverride {
            command: Some(vec![
                "/bin/sh".into(),
                "-c".into(),
                FAKE_FAILOVER_CLAUDE.into(),
                "fake-claude".into(),
            ]),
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
        name: "failover-test".into(),
        harnesses,
        inputs: BTreeMap::new(),
        cwd: Some(dir.to_path_buf()),
        default_timeout_secs: Some(10),
        permission_mode: None,
        max_parallel: Some(1),
        watchdog: Some(crate::config::Watchdog {
            retry: Some(0),
            ..Default::default()
        }),
        tasks: vec![a, echo_task("b", &["a"])],
        failover: Some(crate::config::Failover {
            mode: Some(mode),
            to: Some(
                candidates
                    .iter()
                    .map(|raw| crate::config::FailoverTarget::parse(raw).unwrap())
                    .collect(),
            ),
            max_handoffs: Some(max_handoffs),
            on: None,
        }),
    }
}

fn spawn_failover_run(tr: &TrackedRun, em: &Emitter) -> tokio::task::JoinHandle<()> {
    let tr = tr.clone();
    let em = em.clone();
    tokio::spawn(async move { tr.run_all(&em).await })
}

async fn wait_failover_status(em: &Emitter, node: &str, status: TaskStatus) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = em.snapshot();
        if snap.nodes[node].status == status {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "node '{node}' did not reach {status:?}: {:?}",
            snap.nodes[node].status
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn failover_action(state: &RunState, node: &str) -> crate::state::PendingAction {
    state
        .pending_actions
        .iter()
        .find(|action| {
            matches!(
                &action.payload,
                crate::state::PendingActionKind::Failover { node: id, .. } if id == node
            )
        })
        .cloned()
        .expect("failover pending action")
}

#[tokio::test]
async fn failover_auto_hands_off_to_the_first_candidate_and_unblocks_consumers() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-auto"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Auto, &["claude/good"], 2);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    let a = &snap.nodes["a"];
    assert_eq!(a.status, TaskStatus::Done, "{a:?}");
    assert_eq!(a.model.as_deref(), Some("good"));
    assert!(a.output.contains("fallback-good"), "{}", a.output);
    assert_eq!(
        a.metrics.as_ref().map(|m| m.handoffs),
        Some(1),
        "cross-pair handoff counted: {:?}",
        a.metrics
    );
    assert!(
        a.turns.iter().any(|turn| {
            turn.role == Role::System && turn.text.contains("handing off to claude·good")
        }),
        "system handoff turn missing: {:?}",
        a.turns
    );
    assert_eq!(
        snap.nodes["b"].status,
        TaskStatus::Done,
        "consumer must not be skipped while failover is open: {:?}",
        snap.nodes["b"]
    );
    let action = failover_action(&snap, "a");
    assert_eq!(action.status, crate::state::PendingActionStatus::Approved);
    assert_eq!(action.resolution.as_deref(), Some("candidate:claude/good"));

    let manifest: artifacts::Manifest =
        serde_json::from_str(&std::fs::read_to_string(dir.join("run/manifest.json")).unwrap())
            .unwrap();
    let entry = &manifest.tasks["a"];
    assert!(
        entry.attempts.values().any(|attempt| {
            attempt.status == "done"
                && attempt.details.handoff_from.as_ref().is_some_and(|from| {
                    from.harness == "claude"
                        && from.model.as_deref() == Some("bad")
                        && from.class == crate::watchdog::FailureClass::ProviderQuota
                })
        }),
        "successful continuation attempt carries handoff provenance: {:?}",
        entry.attempts
    );
    let persisted: Flow = serde_yaml::from_str(
        &std::fs::read_to_string(dir.join("run/flow.yml")).expect("run flow.yml"),
    )
    .unwrap();
    assert_eq!(persisted.tasks[0].model.as_deref(), Some("good"));
    let prompts = std::fs::read_to_string(dir.join("prompts.log")).unwrap();
    assert!(
        prompts.contains("# Zori continuation handoff")
            && prompts.contains("class: `provider_quota`")
            && prompts.contains("- attempts: `")
            && prompts.contains("SAME workspace"),
        "handoff brief v2 reached the replacement harness: {prompts}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_ask_parks_without_skipping_consumers_and_approve_continues() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-ask"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;

    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Waiting);
    assert_eq!(
        snap.nodes["b"].status,
        TaskStatus::Pending,
        "consumer waits instead of taking the D3 skipped cascade"
    );
    let action = failover_action(&snap, "a");
    assert!(action.is_pending());
    match &action.payload {
        crate::state::PendingActionKind::Failover {
            failure,
            candidates,
            same_pair_retry,
            ..
        } => {
            assert_eq!(failure.class, crate::watchdog::FailureClass::ProviderQuota);
            assert!(failure.retry_after.is_some());
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].label(), "claude/good");
            assert!(*same_pair_retry);
        }
        other => panic!("unexpected action payload: {other:?}"),
    }

    let launch = tr
        .approve_failover_action(&em, &action.id, None, None)
        .expect("approve first failover candidate");
    tr.continue_claimed(&em, launch.claim, launch.prior)
        .await
        .expect("failover continuation");
    driver.await.expect("initial scheduler worker");
    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Done);
    assert_eq!(snap.nodes["a"].model.as_deref(), Some("good"));
    assert_eq!(snap.nodes["b"].status, TaskStatus::Done);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_same_pair_retry_does_not_consume_handoff_budget() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-retry"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 1);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;
    let action = failover_action(&em.snapshot(), "a");

    // Simulate the provider quota resetting while the decision is open.
    std::fs::write(dir.join("recover-marker"), "reset").unwrap();
    let launch = tr
        .approve_failover_action(&em, &action.id, Some("retry_same_pair"), None)
        .expect("same-pair retry is a valid failover decision");
    tr.continue_claimed(&em, launch.claim, launch.prior)
        .await
        .expect("failover continuation");
    driver.await.expect("initial scheduler worker");

    let snap = em.snapshot();
    let a = &snap.nodes["a"];
    assert_eq!(a.status, TaskStatus::Done);
    assert_eq!(a.model.as_deref(), Some("bad"));
    assert_eq!(
        a.metrics.as_ref().map(|m| m.handoffs),
        Some(0),
        "same-pair retry is not a handoff"
    );
    let action = failover_action(&snap, "a");
    assert_eq!(action.resolution.as_deref(), Some("retry_same_pair"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_max_handoffs_exhaustion_fails_and_restores_d3() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-exhaust"));
    let flow = failover_flow(
        &dir,
        crate::config::FailoverMode::Auto,
        &["claude/also-bad", "claude/good"],
        1,
    );
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    // Wait for the automatic continuation to run; run_all returns after the
    // first worker parks, while the continuation is a separate driver task.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snap = em.snapshot();
        if snap.nodes["a"].status == TaskStatus::Failed {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "exhausted failover did not fail: {:?}",
            snap.nodes["a"].status
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let snap = em.snapshot();
    let a = &snap.nodes["a"];
    assert_eq!(a.model.as_deref(), Some("also-bad"));
    assert_eq!(a.metrics.as_ref().map(|m| m.handoffs), Some(1));
    assert_eq!(
        a.metrics
            .as_ref()
            .and_then(|m| m.last_failure.as_ref())
            .map(|f| f.class),
        Some(crate::watchdog::FailureClass::ProviderQuota)
    );
    assert_eq!(
        snap.nodes["b"].status,
        TaskStatus::Skipped,
        "ordinary D3 cascade resumes only after failover is impossible"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_repeated_handoffs_do_not_loop_back_to_a_tried_pair() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-no-loop"));
    let flow = failover_flow(
        &dir,
        crate::config::FailoverMode::Auto,
        &["claude/bad", "claude/also-bad", "claude/good"],
        2,
    );
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;
    wait_failover_status(&em, "a", TaskStatus::Done).await;

    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].model.as_deref(), Some("good"));
    assert_eq!(
        snap.nodes["a"].metrics.as_ref().map(|m| m.handoffs),
        Some(2)
    );
    assert_eq!(snap.nodes["b"].status, TaskStatus::Done);
    let resolutions: Vec<_> = snap
        .pending_actions
        .iter()
        .filter(|action| {
            matches!(
                &action.payload,
                crate::state::PendingActionKind::Failover { node, .. } if node == "a"
            )
        })
        .filter_map(|action| action.resolution.clone())
        .collect();
    assert_eq!(
        resolutions,
        vec![
            "candidate:claude/also-bad".to_string(),
            "candidate:claude/good".to_string()
        ],
        "the second failure must skip both the original and current failed pairs"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_implicit_fleet_candidates_prefer_pairs_used_in_the_run() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-fleet-order"));
    let mut flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    flow.failover.as_mut().unwrap().to = None;
    let mut run_pair = echo_task("elsewhere", &[]);
    run_pair.harness = "opencode".into();
    run_pair.model = Some("run-used".into());
    flow.tasks.push(run_pair);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let resolved = crate::config::ResolvedFailover::for_task(&tr.flow, &tr.task("a").unwrap());
    let candidates = tr.failover_candidates_from_fleet(
        &em,
        &resolved,
        &tr.task("a").unwrap(),
        vec![
            crate::config::FailoverTarget::new("claude", Some("bad".into())),
            crate::config::FailoverTarget::new("claude", Some("good".into())),
            crate::config::FailoverTarget::new("opencode", Some("fresh".into())),
            crate::config::FailoverTarget::new("opencode", Some("run-used".into())),
            crate::config::FailoverTarget::new("claude", Some("good".into())),
        ],
    );
    let labels: Vec<_> = candidates.iter().map(|target| target.label()).collect();
    assert_eq!(
        labels,
        vec!["opencode/run-used", "claude/good", "opencode/fresh"],
        "the original pair is filtered, duplicates collapse, and run-used Fleet pairs lead"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_reject_marks_failed_and_skips_consumers() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-reject"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;
    let action = failover_action(&em.snapshot(), "a");

    tr.reject_failover_action(&em, &action.id, Some("operator kept the failure"))
        .expect("reject failover");
    driver.await.expect("initial scheduler worker");
    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Failed);
    assert!(
        snap.nodes["a"].finished_at.is_some(),
        "settling the failover decision closes the node's terminal timestamps"
    );
    assert_eq!(snap.nodes["b"].status, TaskStatus::Skipped);
    let action = failover_action(&snap, "a");
    assert_eq!(action.status, crate::state::PendingActionStatus::Rejected);
    assert_eq!(
        action.resolution.as_deref(),
        Some("operator kept the failure")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_ask_timeout_fails_the_decision_and_restores_d3() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-timeout"));
    let mut flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    flow.watchdog.as_mut().unwrap().ask_timeout_secs = Some(1);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;
    wait_failover_status(&em, "a", TaskStatus::Failed).await;
    driver.await.expect("initial scheduler worker");

    let snap = em.snapshot();
    assert_eq!(snap.nodes["b"].status, TaskStatus::Skipped);
    let action = failover_action(&snap, "a");
    assert_eq!(action.status, crate::state::PendingActionStatus::Rejected);
    assert_eq!(
        action.resolution.as_deref(),
        Some("failover decision timed out")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_ask_with_unattended_and_explicit_candidates_acts_as_auto() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-unattended"));
    let mut flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    flow.watchdog.as_mut().unwrap().unattended = Some(true);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Done);
    assert_eq!(snap.nodes["a"].model.as_deref(), Some("good"));
    assert_eq!(snap.nodes["b"].status, TaskStatus::Done);
    assert_eq!(
        failover_action(&snap, "a").status,
        crate::state::PendingActionStatus::Approved
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_auto_without_explicit_candidates_is_disabled() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-auto-no-to"));
    let mut flow = failover_flow(&dir, crate::config::FailoverMode::Auto, &["claude/good"], 2);
    flow.failover.as_mut().unwrap().to = None;
    let (tr, em) = supervised_fixture(&dir, flow).await;
    tr.run_all(&em).await;

    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Failed);
    assert_eq!(snap.nodes["b"].status, TaskStatus::Skipped);
    assert!(
        !snap.pending_actions.iter().any(|action| matches!(
            action.payload,
            crate::state::PendingActionKind::Failover { .. }
        )),
        "auto must not pick an unapproved Fleet model on its own"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_off_and_workspace_failures_never_park() {
    for (mode, patch) in [
        (crate::config::FailoverMode::Off, false),
        (crate::config::FailoverMode::Auto, true),
    ] {
        let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-disabled"));
        let mut flow = failover_flow(&dir, mode, &["claude/good"], 2);
        if patch {
            flow.tasks[0]
                .env
                .insert("ZORI_FAILOVER_PATCH".into(), "1".into());
        }
        let (tr, em) = supervised_fixture(&dir, flow).await;
        tr.run_all(&em).await;
        let snap = em.snapshot();
        assert_eq!(snap.nodes["a"].status, TaskStatus::Failed);
        assert_eq!(snap.nodes["b"].status, TaskStatus::Skipped);
        assert!(
            !snap.pending_actions.iter().any(|action| matches!(
                action.payload,
                crate::state::PendingActionKind::Failover { .. }
            )),
            "mode {mode:?}, patch {patch}: unexpected failover action"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[tokio::test]
async fn failover_invalid_decisions_do_not_mutate_the_parked_node() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-invalid"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;
    let action = failover_action(&em.snapshot(), "a");

    let bad = crate::config::FailoverTarget::new("nosuch", Some("model".into()));
    assert!(tr
        .approve_failover_action(&em, &action.id, None, Some(bad))
        .is_err());
    assert!(tr
        .approve_failover_action(
            &em,
            &action.id,
            Some("retry_same_pair"),
            Some(crate::config::FailoverTarget::new(
                "claude",
                Some("good".into())
            )),
        )
        .is_err());
    assert!(tr
        .approve_failover_action(&em, &action.id, Some("bogus_resolution"), None)
        .is_err());
    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Waiting);
    assert_eq!(snap.nodes["a"].model.as_deref(), Some("bad"));
    assert!(failover_action(&snap, "a").is_pending());
    assert!(
        !dir.join("run/flow.yml").exists(),
        "failed validation must not persist a flow override"
    );
    tr.reject_failover_action(&em, &action.id, None).unwrap();
    driver.await.expect("initial scheduler worker");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_parked_node_rejects_operator_answers() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-answer-gate"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;
    let action = failover_action(&em.snapshot(), "a");
    em.mutate_control(|st| {
        st.nodes
            .get_mut("a")
            .unwrap()
            .questions
            .push(crate::state::OperatorQuestion {
                id: 1,
                text: "inline question left by the failed attempt".into(),
                options: vec![],
                inline: true,
                answer: None,
                closed: false,
            });
    });

    let err = tr
        .answer(&em, "a", "operator input")
        .await
        .expect_err("a failover-parked node is not an ASK park");
    assert!(
        err.to_string().contains("parked for failover"),
        "unexpected error: {err:#}"
    );
    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Waiting);
    assert!(
        snap.nodes["a"].questions.iter().all(|q| q.answer.is_none()),
        "rejected failover input must not be recorded as an ASK answer"
    );
    assert!(failover_action(&snap, "a").is_pending());
    tr.reject_failover_action(&em, &action.id, None).unwrap();
    driver.await.expect("initial scheduler worker");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_approve_rechecks_the_handoff_budget() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-budget-gate"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 1);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;
    let action = failover_action(&em.snapshot(), "a");
    let mut prior = action.clone();
    prior.id = format!("{}-prior", action.id);
    prior.status = crate::state::PendingActionStatus::Approved;
    prior.resolved_at = Some(now_secs());
    prior.resolution = Some("candidate:claude/previous".into());
    em.mutate_control(|st| st.pending_actions.insert(0, prior));

    for decision in [None, Some("retry_same_pair")] {
        let err = match tr.approve_failover_action(&em, &action.id, decision, None) {
            Err(err) => err,
            Ok(_) => panic!("an action beyond the handoff budget must not approve"),
        };
        assert!(
            err.to_string().contains("handoff budget exhausted"),
            "unexpected error for {decision:?}: {err}"
        );
    }
    let snap = em.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Waiting);
    assert_eq!(snap.nodes["a"].model.as_deref(), Some("bad"));
    assert!(snap
        .pending_actions
        .iter()
        .find(|pending| pending.id == action.id)
        .is_some_and(|pending| pending.is_pending()));
    assert!(
        !dir.join("run/flow.yml").exists(),
        "a rejected over-budget approval must not persist a flow override"
    );
    tr.reject_failover_action(&em, &action.id, None).unwrap();
    driver.await.expect("initial scheduler worker");
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn stopping_a_parked_failover_cancels_the_action_without_losing_the_cascade() {
    let dir = std::env::temp_dir().join(artifacts::new_run_id("failover-stop"));
    let flow = failover_flow(&dir, crate::config::FailoverMode::Ask, &["claude/good"], 2);
    let (tr, em) = supervised_fixture(&dir, flow).await;
    let driver = spawn_failover_run(&tr, &em);
    wait_failover_status(&em, "a", TaskStatus::Waiting).await;

    tr.stop_node("a");
    wait_failover_status(&em, "a", TaskStatus::Stopped).await;
    driver.await.expect("initial scheduler worker");
    let snap = em.snapshot();
    assert_eq!(snap.nodes["b"].status, TaskStatus::Skipped);
    let action = failover_action(&snap, "a");
    assert_eq!(action.status, crate::state::PendingActionStatus::Cancelled);
    assert_eq!(action.resolution.as_deref(), Some("stopped by operator"));
    std::fs::remove_dir_all(dir).unwrap();
}
