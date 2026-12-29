use super::*;
use crate::runner::{claim_node, rerunnable, NodeAction};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn new_crew_defaults_to_worktree_only_inside_git_unless_explicit() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-crew-default"));
    let repo = dir.join("repo");
    let plain = dir.join("plain");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&plain).unwrap();
    for args in [
        vec!["init", "-q"],
        vec!["config", "user.email", "test@example.com"],
        vec!["config", "user.name", "Test"],
    ] {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(&args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {:?}", out.stderr);
    }

    let spec = |cwd: &Path| {
        serde_json::json!({
            "name": "default-test",
            "cwd": cwd,
            "tasks": [{ "id": "dev", "harness": "echo", "in": "" }]
        })
    };
    let mut git_flow: crate::config::Flow = serde_json::from_value(spec(&repo)).unwrap();
    super::crew::apply_crew_workspace_default(&mut git_flow);
    assert_eq!(
        git_flow.crew.unwrap().workspace,
        Some(crate::config::CrewWorkspaceMode::Worktree)
    );

    let mut plain_flow: crate::config::Flow = serde_json::from_value(spec(&plain)).unwrap();
    super::crew::apply_crew_workspace_default(&mut plain_flow);
    assert!(
        plain_flow
            .crew
            .as_ref()
            .and_then(|crew| crew.workspace)
            .is_none(),
        "non-git directories must keep the backwards-compatible shared default"
    );

    let mut explicit: crate::config::Flow = serde_json::from_value(spec(&repo)).unwrap();
    explicit.crew = Some(crate::config::CrewConfig {
        workspace: Some(crate::config::CrewWorkspaceMode::Shared),
        ..Default::default()
    });
    super::crew::apply_crew_workspace_default(&mut explicit);
    assert_eq!(
        explicit.crew.unwrap().workspace,
        Some(crate::config::CrewWorkspaceMode::Shared)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// Review (minor): a handler panicking under the registry lock used to
// poison the shared mutex so every later `lock().unwrap()` in every
// handler died — one run's panic shut the whole console. The registry
// only holds Arc handles, so lock_recovering must enter a poisoned lock
// loudly and hand back the still-valid data.
#[test]
fn lock_recovering_enters_a_poisoned_mutex() {
    let m: Mutex<Vec<u32>> = Mutex::new(vec![1, 2]);
    // Poison it: panic while the guard is held.
    std::thread::scope(|s| {
        s.spawn(|| {
            let _g = m.lock().unwrap();
            panic!("handler exploded");
        })
        .join()
        .unwrap_err(); // the spawn thread panicked; scope unwinds here
    });
    assert!(m.is_poisoned());
    // Recovery: the guard comes back and the old contents are intact.
    {
        let g = lock_recovering(&m, "test registry");
        assert_eq!(*g, vec![1, 2]);
    }
}

// Review (minor): the Host/Origin boundary (F10) had no direct coverage —
// the rebinding/CSRF guard was reachable only through a live server. Pin
// the pure allow-set logic: the address the server bound, IPv6 bracket
// forms browsers actually send, `null` origins, and foreign hosts.
#[test]
fn allowed_hosts_accepts_the_bind_and_rejects_foreign() {
    let loopback = AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap());
    // Loopback names are always in the set, even for a LAN bind.
    assert!(
        loopback.allows_host("127.0.0.1:8787"),
        "the bound host+port"
    );
    assert!(
        loopback.allows_host("localhost:8787"),
        "localhost always answers"
    );
    assert!(
        loopback.allows_host("LOCALHOST"),
        "host is matched case-insensitively"
    );
    assert!(
        loopback.allows_host("[::1]:9000"),
        "bracketed IPv6 loopback"
    );
    assert!(
        !loopback.allows_host("evil.example"),
        "a foreign host is rejected"
    );
    assert!(!loopback.allows_host(""), "empty host is rejected");

    // A LAN bind adds exactly its own address (any port), nothing more.
    let lan = AllowedHosts::for_bind("192.168.1.5:8787".parse().unwrap());
    assert!(
        lan.allows_host("192.168.1.5:1234"),
        "the bind answers any port"
    );
    assert!(
        lan.allows_host("localhost"),
        "loopback still served on the same box"
    );
    assert!(!lan.allows_host("192.168.1.6"), "a sibling host is foreign");
}

#[test]
fn allowed_origin_accepts_matching_and_rejects_foreign_and_null() {
    let hosts = AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap());
    assert!(
        hosts.allows_origin("http://127.0.0.1:8787"),
        "same-origin POST"
    );
    assert!(
        hosts.allows_origin("https://localhost:8787"),
        "https + any scheme"
    );
    assert!(
        !hosts.allows_origin("http://evil.example"),
        "a foreign origin is refused"
    );
    // Sandboxed/file contexts send the literal `null` origin: never local.
    assert!(!hosts.allows_origin("null"), "null origin is foreign");
    assert!(!hosts.allows_origin(""), "empty origin is foreign");
    assert!(
        !hosts.allows_origin("127.0.0.1:8787"),
        "a bare host is not an origin"
    );
}

#[test]
fn normalize_host_strips_port_and_brackets_and_lowercases() {
    assert_eq!(normalize_host("127.0.0.1:8787"), "127.0.0.1");
    assert_eq!(normalize_host("[::1]:9000"), "::1");
    assert_eq!(normalize_host("LOCALHOST"), "localhost");
    assert_eq!(normalize_host("  Example.COM:80  "), "example.com");
    // A bare (unbracketed) IPv6 literal has no port to strip.
    assert_eq!(normalize_host("::1"), "::1");
    // A trailing colon with no digits is not a port; leave the token intact.
    assert_eq!(normalize_host("host:"), "host:");
}

#[test]
fn manifest_run_inputs_reads_effective_inputs() {
    // Review M2: after a restart the run's inputs must come from the
    // manifest (the effective map), not from YAML defaults alone.
    let uniq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("zori-ui-inputs-{}-{}", std::process::id(), uniq));
    std::fs::create_dir_all(&dir).unwrap();
    let m = crate::artifacts::Manifest::new(
        "r1",
        "f",
        None,
        &std::collections::BTreeMap::from([
            ("k".to_string(), "override".to_string()),
            ("only_boot".to_string(), "v".to_string()),
        ]),
        &[],
    );
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_string(&m).unwrap(),
    )
    .unwrap();
    let mut got = manifest_run_inputs(&dir, "r1");
    got.sort();
    assert_eq!(
        got,
        vec![
            ("k".to_string(), "override".to_string()),
            ("only_boot".to_string(), "v".to_string())
        ]
    );
    // missing manifest → empty (old behaviour: YAML defaults)
    assert!(manifest_run_inputs(&dir.join("nowhere"), "r1").is_empty());
    // corrupt manifest → empty with a warning, never a panic
    std::fs::write(dir.join("manifest.json"), b"{ broken").unwrap();
    assert!(manifest_run_inputs(&dir, "r1").is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

// Review M8: the old save path checked `exists()` then wrote with a plain
// write — two concurrent saves clobbered each other. claim_flow_file must
// hand every writer a distinct file, including same-second saves.
#[tokio::test]
async fn claim_flow_file_never_clobbers() {
    let uniq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("zori-ui-flows-{}-{}", std::process::id(), uniq));
    // Two writers racing for the same name both succeed, on distinct paths.
    let (a, b) = tokio::join!(
        claim_flow_file(&dir, "review", "name: a\n"),
        claim_flow_file(&dir, "review", "name: b\n")
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_ne!(a, b, "colliding saves must land on distinct files");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "name: a\n");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "name: b\n");
    // A third save of the same name gets yet another file, with suffix.
    let c = claim_flow_file(&dir, "review", "name: c\n").await.unwrap();
    assert_ne!(c, a);
    assert_ne!(c, b);
    assert_eq!(std::fs::read_to_string(&c).unwrap(), "name: c\n");
    assert!(c
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("review-"));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn slug_sanitizes_flow_name() {
    assert_eq!(slug("Review Pipeline"), "review-pipeline");
    assert_eq!(slug("a/b c"), "a-b-c");
    assert_eq!(slug(""), "run");
}

#[test]
fn rerunnable_covers_failed_and_skipped_but_not_inflight() {
    assert!(rerunnable(TaskStatus::Done));
    assert!(rerunnable(TaskStatus::Stale));
    // The owner's case: a node died on a typo'd model — rerun must work.
    assert!(rerunnable(TaskStatus::Failed));
    assert!(rerunnable(TaskStatus::Skipped));
    assert!(!rerunnable(TaskStatus::Queued));
    assert!(!rerunnable(TaskStatus::Running));
    assert!(!rerunnable(TaskStatus::Supervising));
    assert!(!rerunnable(TaskStatus::Waiting));
    assert!(!rerunnable(TaskStatus::Pending));
}

#[test]
fn task_edit_accepts_leaf_fixes_but_not_topology() {
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n    depends_on: [b]\n  - id: b\n    harness: echo\n    in: seed\n");
    let existing = f.tasks.iter().find(|t| t.id == "a").unwrap();

    // Same id + deps, leaf fields corrected (the typo'd-model case): ok.
    let mut fix = existing.clone();
    fix.in_field = "hi, corrected".into();
    fix.out = Some("shorter answer".into());
    fix.model = None;
    fix.workspace = Some(crate::config::Workspace::Worktree);
    fix.check = Some("cargo test".into());
    assert!(validate_task_edit("a", existing, &fix, &f).is_ok());

    // Dropping an explicit dep = topology change: rejected.
    let mut topo = existing.clone();
    topo.depends_on = vec![];
    assert!(validate_task_edit("a", existing, &topo, &f).is_err());

    // Adding a ${steps.x.output} ref wires a new edge: rejected.
    let mut refed = existing.clone();
    refed.in_field = "take ${steps.c.output}".into();
    assert!(validate_task_edit("a", existing, &refed, &f).is_err());

    // Review/provenance relations are graph facts, not editable leaf config.
    let mut relation = existing.clone();
    relation.reviews = Some("b".into());
    assert!(validate_task_edit("a", existing, &relation, &f).is_err());
    let mut continuation = existing.clone();
    continuation.continues = Some("b".into());
    assert!(validate_task_edit("a", existing, &continuation, &f).is_err());

    // Id must match the node being re-run exactly: overrides are keyed by the
    // untrimmed id, so even surrounding whitespace would store a confirmed
    // correction under a different node key.
    let mut wrong = existing.clone();
    wrong.id = "zz".into();
    assert!(validate_task_edit("a", existing, &wrong, &f).is_err());
    let mut padded = existing.clone();
    padded.id = " a".into();
    let err = validate_task_edit("a", existing, &padded, &f).unwrap_err();
    assert!(err.contains("exactly"), "{err}");

    // An emptied prompt is fine when a dependency feeds it (edges carry
    // data: dep b lands as a `# b` section), but a node with nothing
    // feeding it must keep its text — that would be a guaranteed
    // driver failure.
    let mut empty = existing.clone();
    empty.in_field = "   ".into();
    assert!(validate_task_edit("a", existing, &empty, &f).is_ok());
    let b = f.tasks.iter().find(|t| t.id == "b").unwrap();
    let mut b_empty = b.clone();
    b_empty.in_field = "".into();
    assert!(validate_task_edit("b", b, &b_empty, &f).is_err());

    // Model on a harness that cannot set one: rejected with the reason.
    let mut modelled = existing.clone();
    modelled.model = Some("gpt-9".into());
    let e = validate_task_edit("a", existing, &modelled, &f).unwrap_err();
    assert!(e.contains("model"), "{e}");

    // Leaf validation matches the boot validator for Derby objective checks.
    let mut bad_check = existing.clone();
    bad_check.check = Some("   ".into());
    let e = validate_task_edit("a", existing, &bad_check, &f).unwrap_err();
    assert!(e.contains("check"), "{e}");
}

#[test]
fn task_edit_resolves_custom_harnesses_from_the_flow() {
    // A flow-local harness fix (point the task at a working command) is a
    // legal correction — resolve must consult the run's own table.
    let f = spec(
        "name: x\nharnesses:\n  fine:\n    command: [/bin/echo]\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n",
    );
    let existing = f.tasks.iter().find(|t| t.id == "a").unwrap();
    let mut fix = existing.clone();
    fix.harness = "fine".into();
    assert!(validate_task_edit("a", existing, &fix, &f).is_ok(),);

    // …but an id neither builtin nor in the flow is still unknown.
    let mut ghost = existing.clone();
    ghost.harness = "nosuch".into();
    assert!(validate_task_edit("a", existing, &ghost, &f).is_err());
}

#[test]
fn run_status_summary_is_lowercase_debug() {
    assert_eq!(
        format!("{:?}", crate::state::RunStatus::Completed).to_lowercase(),
        "completed"
    );
}

fn spec(yaml: &str) -> Flow {
    serde_yaml::from_str(yaml).expect("test spec must parse")
}

#[test]
fn validate_accepts_a_valid_flow_and_returns_levels() {
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hello\n");
    let plan = validate_spec(&f).expect("valid");
    assert_eq!(plan.levels, vec![vec!["a".to_string()]]);
}

#[test]
fn validate_check_accepts_commands_and_rejects_blank_or_oversized_values() {
    let mut flow = spec("name: x\ntasks:\n  - {id: a, harness: echo, in: hello, workspace: worktree, check: cargo test}\n");
    assert!(validate_spec(&flow).is_ok());
    for invalid in [String::from("  "), "x".repeat(2001)] {
        flow.tasks[0].check = Some(invalid);
        assert!(validate_spec(&flow).unwrap_err().contains("check"));
    }
}

#[test]
fn validate_rejects_unknown_harness() {
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: nosuch-cli\n    in: hi\n");
    let e = validate_spec(&f).unwrap_err();
    assert!(e.contains("nosuch-cli"), "{e}");
}

#[test]
fn validate_rejects_model_on_a_harness_without_model_support() {
    // echo never sets a model per run — the builder must say so, not boot a
    // run that dies at the first task.
    assert!(
        !crate::connectors::resolve("echo", None)
            .unwrap()
            .supports_model
    );
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    model: gpt-9\n    in: hi\n");
    let e = validate_spec(&f).unwrap_err();
    assert!(e.contains("model"), "{e}");
}

#[test]
fn validate_rejects_a_cycle() {
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n    depends_on: [b]\n  - id: b\n    harness: echo\n    in: hi\n    depends_on: [a]\n");
    assert!(validate_spec(&f).is_err());
}

#[test]
fn step_refs_extracts_referenced_ids() {
    assert_eq!(
        step_refs("see ${steps.a.output} then ${steps.b.output}"),
        vec!["a", "b"]
    );
    // `.dir` and the legacy bare form are data references too; dedup, and
    // non-step keys are ignored.
    assert_eq!(
        step_refs("${steps.a.output}${steps.a.output}${steps.b.dir}${steps.c}${inputs.x}"),
        vec!["a", "b", "c"]
    );
    assert!(step_refs("no refs here").is_empty());
}

#[test]
fn merge_ref_deps_folds_prompt_references_into_edges() {
    let mut f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n  - id: b\n    harness: echo\n    in: \"${steps.a.output}\"\n");
    merge_ref_deps(&mut f);
    let b = f.tasks.iter().find(|t| t.id == "b").unwrap();
    assert_eq!(b.depends_on, vec!["a".to_string()]);
}

#[test]
fn input_refs_extracts_keys() {
    assert_eq!(
        input_refs("${inputs.a} and ${inputs.topic}"),
        vec!["a", "topic"]
    );
    // dedup; ${steps.*} is not an input
    assert_eq!(
        input_refs("${inputs.a}${inputs.a}${steps.b.output}"),
        vec!["a"]
    );
    assert!(input_refs("no refs").is_empty());
}

#[test]
fn missing_inputs_names_unsupplied_keys() {
    // prompt referenced, never supplied by the flow → the lost-inputs bug.
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: \"${inputs.prompt}\"\n");
    assert_eq!(missing_inputs(&f, &[]), vec!["prompt".to_string()]);
    // supplied by the flow's inputs block → fine
    let f = spec("name: x\ninputs:\n  prompt: topic\ntasks:\n  - id: a\n    harness: echo\n    in: \"${inputs.prompt}\"\n");
    assert!(missing_inputs(&f, &[]).is_empty());
    // supplied only at boot (--input) → fine
    assert!(missing_inputs(
        &spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: \"${inputs.prompt}\"\n"),
        &["prompt".to_string()]
    )
    .is_empty());
    // referenced in `out` too, not just `in`
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n    out: \"about ${inputs.topic}\"\n");
    assert_eq!(missing_inputs(&f, &[]), vec!["topic".to_string()]);
}

#[test]
fn upstream_closure_is_the_node_plus_all_ancestors() {
    //  a ← b ← c  and an unrelated  d . Running c pulls in b and a, never d.
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n  - id: b\n    harness: echo\n    in: hi\n    depends_on: [a]\n  - id: c\n    harness: echo\n    in: hi\n    depends_on: [b]\n  - id: d\n    harness: echo\n    in: hi\n");
    let c = upstream_closure(&f, "c").unwrap();
    let mut want = std::collections::HashSet::new();
    for id in ["a", "b", "c"] {
        want.insert(id.to_string());
    }
    assert_eq!(c, want);
    // a leaf with no deps closes to itself alone
    assert_eq!(upstream_closure(&f, "a").unwrap().len(), 1);
    // a name the flow does not have is the canvas asking to run a block
    // that isn't there — a caller error, not an empty closure.
    assert!(upstream_closure(&f, "zz").is_err());
}

#[test]
fn missing_inputs_filtered_ignores_nodes_outside_the_closure() {
    // b (outside) references ${inputs.topic}; a (the focused node) is clean.
    // A focused run of `a` must boot despite b's unsupplied input — only
    // the closure it executes needs its inputs satisfied.
    let yaml = "name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n  - id: b\n    harness: echo\n    in: \"${inputs.topic}\"\n    depends_on: [a]\n";
    let f = spec(yaml);
    // unfiltered, the whole flow is blocked by topic…
    assert_eq!(missing_inputs(&f, &[]), vec!["topic".to_string()]);
    // …but a focused run of a only inspects a → nothing missing.
    let only = upstream_closure(&f, "a").unwrap();
    assert!(missing_inputs_filtered(&f, &[], Some(&only)).is_empty());
    // focusing b (which pulls in itself) still needs topic.
    let only_b = upstream_closure(&f, "b").unwrap();
    assert_eq!(
        missing_inputs_filtered(&f, &[], Some(&only_b)),
        vec!["topic".to_string()]
    );
}

#[test]
fn saved_yaml_roundtrips_and_drops_empty_fields() {
    let f = spec("name: x\ntasks:\n  - id: a\n    harness: echo\n    in: hi\n  - id: b\n    harness: echo\n    in: \"${steps.a.output}\"\n");
    let yaml = spec_to_yaml(&f).unwrap();
    // The ref-implied edge is on disk, so the file matches the validated plan.
    assert!(yaml.contains("depends_on"), "{yaml}");
    // skip_serializing_if keeps unset optionals out of the file.
    assert!(
        !yaml.contains("model:"),
        "unset model should not appear:\n{yaml}"
    );
    // …and it parses back to the same DAG.
    let reparsed = spec(&yaml);
    assert_eq!(reparsed.tasks.len(), 2);
    assert_eq!(reparsed.tasks[1].depends_on, vec!["a".to_string()]);
}

// ---- review M3/M4: the atomic claim gate ------------------------------

/// An emitter over a chain `a → b → c` (b depends on a, c on b) with the
/// given statuses; the closure receives them in chain order.
fn gate_emitter(statuses: [TaskStatus; 3]) -> Emitter {
    let tasks: Vec<crate::state::TaskMeta> = vec![
        ("a".into(), "echo".into(), None, false, vec![]),
        ("b".into(), "echo".into(), None, false, vec!["a".into()]),
        ("c".into(), "echo".into(), None, false, vec!["b".into()]),
    ];
    let mut st = RunState::new(
        "gate-1".into(),
        "gate".into(),
        "gate.yml".into(),
        None,
        vec![
            vec!["a".to_string()],
            vec!["b".to_string()],
            vec!["c".to_string()],
        ],
        &tasks,
    );
    for (node, s) in st.nodes.values_mut().zip(statuses) {
        node.status = s;
        node.session = Some(crate::state::SessionRef::Echo);
    }
    Emitter::new(st)
}

#[test]
fn place_proposal_transition_is_hash_guarded_and_independent_of_status() {
    let em = gate_emitter([TaskStatus::Done, TaskStatus::Done, TaskStatus::Done]);
    em.mutate(|st| {
        st.nodes.get_mut("a").unwrap().proposal = Some(crate::state::FlowProposal {
            raw: "name: x".into(),
            hash: "h1".into(),
            valid: true,
            errors: vec![],
            warnings: vec![],
            levels: vec![],
            spec: None,
            preview: None,
            turn: None,
            base: None,
            placed_at: None,
            fix_rounds: 0,
            status: crate::state::ProposalStatus::Proposed,
            run_id: None,
            ts: 0,
        });
    })
    .unwrap();
    let before_changed = em.snapshot().rev;
    assert_eq!(
        proposal::place_proposal_transition(&em, "a", "other"),
        proposal::PlaceProposalOutcome::Changed
    );
    assert_eq!(
        em.snapshot().rev,
        before_changed,
        "a hash mismatch must not publish a mutation"
    );
    assert_eq!(
        em.snapshot().nodes["a"].proposal.as_ref().unwrap().status,
        crate::state::ProposalStatus::Proposed
    );
    assert_eq!(
        proposal::place_proposal_transition(&em, "a", "h1"),
        proposal::PlaceProposalOutcome::Placed
    );
    let placed = em.snapshot().nodes["a"].proposal.as_ref().unwrap().clone();
    assert_eq!(placed.status, crate::state::ProposalStatus::Proposed);
    assert!(placed.placed_at.is_some());
    let before_repeat = em.snapshot().rev;
    assert_eq!(
        proposal::place_proposal_transition(&em, "a", "h1"),
        proposal::PlaceProposalOutcome::Placed,
        "marking the same proposal placed twice is harmless"
    );
    assert_eq!(
        em.snapshot().rev,
        before_repeat,
        "an already-placed marker must not publish a mutation"
    );
    em.mutate(|st| {
        let p = st.nodes.get_mut("a").unwrap().proposal.as_mut().unwrap();
        p.status = crate::state::ProposalStatus::Launched;
        p.placed_at = None;
    })
    .unwrap();
    assert_eq!(
        proposal::place_proposal_transition(&em, "a", "h1"),
        proposal::PlaceProposalOutcome::Placed,
        "a racing Run click may close the card before the placement marker arrives"
    );
    let placed = em.snapshot().nodes["a"].proposal.as_ref().unwrap().clone();
    assert_eq!(placed.status, crate::state::ProposalStatus::Launched);
    assert!(placed.placed_at.is_some());
    let before_missing = em.snapshot().rev;
    assert_eq!(
        proposal::place_proposal_transition(&em, "missing", "h1"),
        proposal::PlaceProposalOutcome::Missing
    );
    assert_eq!(
        em.snapshot().rev,
        before_missing,
        "a missing proposal must not publish a mutation"
    );
}

/// The disk snapshot is written asynchronously after the live status changes.
async fn wait_for_persisted_snapshot(emitter: &Emitter) {
    let snapshot = emitter.snapshot();
    let path = snapshot.out_dir.as_ref().unwrap().join("state.json");
    let expected = serde_json::to_value(&snapshot).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            // state.json is intentionally a compact projection: journaled
            // detail lives in activity.jsonl. Compare the semantic full state
            // after hydrating that journal, not the physical JSON bytes.
            let actual = tokio::fs::read_to_string(&path)
                .await
                .ok()
                .and_then(|text| serde_json::from_str::<RunState>(&text).ok())
                .map(|mut persisted| {
                    crate::state::hydrate_run_details(&mut persisted);
                    serde_json::to_value(&persisted).unwrap()
                });
            if actual.as_ref() == Some(&expected) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("run snapshot persisted");
}

async fn unload_run(state: &AppState, run_id: &str, handle: RunHandle) {
    let managed = runs_guard(&state.runs).remove(run_id);
    drop(handle);
    if let Some(managed) = managed {
        let persister = managed.persister.clone();
        drop(managed);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), persister.finished())
                .await
                .is_ok(),
            "run persister did not exit"
        );
    }
}

async fn teardown_run_fixtures(state: &AppState, runs: Vec<(String, RunHandle)>, dir: PathBuf) {
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), state.drivers.closed())
            .await
            .is_ok(),
        "test drivers did not settle before cleanup"
    );
    for (run_id, handle) in runs {
        unload_run(state, &run_id, handle).await;
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn shutdown_without_pending_actions_or_live_nodes_preserves_state_and_file() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("shutdown-noop"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: shutdown-noop
cwd: __CWD__
tasks:
  - {id: a, harness: echo, in: hi}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "a", TaskStatus::Done).await;
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), state.drivers.closed())
            .await
            .is_ok(),
        "echo driver did not settle"
    );
    wait_for_persisted_snapshot(&m.emitter).await;

    let state_handle = m.emitter.state_handle();
    let before = {
        let st = state_handle.lock().unwrap();
        (st.updated_at, st.activity_at, st.rev)
    };
    let state_path = m
        .emitter
        .snapshot()
        .out_dir
        .as_ref()
        .unwrap()
        .join("state.json");
    let canonical = std::fs::read(&state_path).unwrap();
    let mut padded = canonical.clone();
    padded.extend_from_slice(b"\n\n");
    std::fs::write(&state_path, &padded).unwrap();
    drop(m);

    router::settle_shutdown(&state).await;

    let after = {
        let st = state_handle.lock().unwrap();
        (st.updated_at, st.activity_at, st.rev)
    };
    assert_eq!(after, before);
    assert_eq!(
        std::fs::read(&state_path).unwrap(),
        padded,
        "a no-op shutdown flush must not rewrite state.json"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn insert_legacy_run(
    state: &AppState,
    name: &str,
    id_millis: u64,
    created_at: u64,
    updated_at: u64,
    node_id: &str,
    configure: impl FnOnce(&mut RunState),
) -> (String, RunHandle) {
    let yaml = format!("name: {name}\ntasks:\n  - {{id: {node_id}, harness: echo, in: hi}}\n");
    let flow = spec(&yaml);
    let run_plan = plan(&flow).unwrap();
    let run_id = format!("{name}-{id_millis}");
    let run_dir = state.runs_root.join(&run_id);
    std::fs::create_dir_all(&run_dir).unwrap();
    let flow_path = run_dir.join("flow.yml");
    std::fs::write(&flow_path, &yaml).unwrap();
    let ownership = super::runs::lock_run_directory(&run_dir).unwrap();
    let tracked = TrackedRun::new(
        flow.clone(),
        run_plan.clone(),
        &[],
        run_dir.clone(),
        run_dir.join("sessions"),
    )
    .unwrap()
    .with_external_shutdown();
    let mut snapshot = RunState::new(
        run_id.clone(),
        flow.name.clone(),
        flow_path,
        Some(run_dir.clone()),
        run_plan.levels.clone(),
        &[(node_id.into(), "echo".into(), None, false, vec![])],
    );
    snapshot.created_at = created_at;
    snapshot.updated_at = updated_at;
    snapshot.activity_at = None;
    snapshot.status = crate::state::RunStatus::Completed;
    snapshot.nodes.get_mut(node_id).unwrap().status = TaskStatus::Done;
    configure(&mut snapshot);

    let emitter = Emitter::new(snapshot);
    let persister = spawn_persister(emitter.clone(), run_dir, ownership);
    runs_guard(&state.runs).insert(
        run_id.clone(),
        ManagedRun {
            crew: None,
            emitter,
            tracked,
            persister,
        },
    );
    let handle = lookup(state, &run_id).unwrap();
    (run_id, handle)
}

fn insert_legacy_summary_run(
    state: &AppState,
    name: &str,
    id_millis: u64,
    created_at: u64,
    evidence_at: u64,
    updated_at: u64,
) -> (String, RunHandle) {
    insert_legacy_run(
        state,
        name,
        id_millis,
        created_at,
        updated_at,
        "a",
        |snapshot| {
            snapshot.nodes.get_mut("a").unwrap().finished_at = Some(evidence_at);
        },
    )
}

#[tokio::test]
async fn runs_list_orders_legacy_history_by_activity_evidence_and_new_activity() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("runs-order"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let now = epoch_secs();
    let old_evidence = now - 4_000;
    let fresh_evidence = now - 1_000;
    let middle_evidence = now - 2_000;
    let corrupted = now - 30;
    let mut runs = Vec::new();
    for (idx, (name, created, evidence, updated)) in [
        ("order-old", now - 5_000, old_evidence, corrupted + 2),
        ("order-fresh", now - 4_500, fresh_evidence, corrupted),
        ("order-middle", now - 3_000, middle_evidence, corrupted + 1),
    ]
    .into_iter()
    .enumerate()
    {
        runs.push(insert_legacy_summary_run(
            &state,
            name,
            now * 1_000 + idx as u64,
            created,
            evidence,
            updated,
        ));
    }

    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let ids = |body: &serde_json::Value| {
        body.as_array()
            .unwrap()
            .iter()
            .map(|row| row["run_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let (status, body) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        ids(&body),
        vec![runs[1].0.clone(), runs[2].0.clone(), runs[0].0.clone()],
        "close mass-updated timestamps must not override activity evidence: {body}"
    );
    let rows = body.as_array().unwrap();
    assert_eq!(rows[0]["activity_at"], fresh_evidence);
    assert_eq!(rows[1]["activity_at"], middle_evidence);
    assert_eq!(rows[2]["activity_at"], old_evidence);

    runs[0]
        .1
        .emitter
        .mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 99;
        })
        .unwrap();
    let (status, body) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        ids(&body),
        vec![runs[0].0.clone(), runs[1].0.clone(), runs[2].0.clone()],
        "a real untimestamped progress mutation must raise the run: {body}"
    );
    assert!(body.as_array().unwrap()[0]["activity_at"]
        .as_u64()
        .is_some_and(|ts| ts > corrupted + 2));

    teardown_run_fixtures(&state, runs, dir).await;
}

#[tokio::test]
async fn runs_list_orders_legacy_chat_by_last_turn_evidence() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("runs-chat-order"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let now = epoch_secs();
    let corrupted = now - 30;
    let pipeline_evidence = now - 2_000;
    let chat_turn = now - 1_000;
    let pipeline = insert_legacy_summary_run(
        &state,
        "order-pipeline",
        now * 1_000 + 1,
        now - 4_000,
        pipeline_evidence,
        corrupted,
    );
    let chat = insert_legacy_run(
        &state,
        "order-chat",
        now * 1_000 + 2,
        now - 5_000,
        corrupted + 1,
        "chat",
        |snapshot| {
            snapshot.is_chat = true;
            let node = snapshot.nodes.get_mut("chat").unwrap();
            node.turns.push(crate::state::Turn {
                role: crate::state::Role::Human,
                text: "build it".into(),
                ts: now - 4_500,
            });
            node.turns.push(crate::state::Turn {
                role: crate::state::Role::Agent,
                text: "proposal".into(),
                ts: chat_turn,
            });
        },
    );

    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let (status, body) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{body}");
    let rows = body.as_array().unwrap();
    let ids = rows
        .iter()
        .map(|row| row["run_id"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec![chat.0.clone(), pipeline.0.clone()],
        "the last legacy chat turn must outrank the older pipeline despite corrupted updated_at: {body}"
    );
    assert_eq!(rows[0]["activity_at"], chat_turn);
    assert_eq!(rows[1]["activity_at"], pipeline_evidence);

    teardown_run_fixtures(&state, vec![pipeline, chat], dir).await;
}

#[tokio::test]
async fn no_op_http_requests_preserve_revision_ordering_and_state_file() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("runs-noop-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let now = epoch_secs();
    let corrupted = now - 30;
    let pipeline = insert_legacy_summary_run(
        &state,
        "noop-pipeline",
        now * 1_000 + 1,
        now - 5_000,
        now - 4_000,
        corrupted,
    );
    let chat = insert_legacy_run(
        &state,
        "noop-chat",
        now * 1_000 + 2,
        now - 4_500,
        corrupted + 1,
        "chat",
        |snapshot| {
            snapshot.is_chat = true;
            snapshot
                .nodes
                .get_mut("chat")
                .unwrap()
                .turns
                .push(crate::state::Turn {
                    role: crate::state::Role::Agent,
                    text: "proposal".into(),
                    ts: now - 3_000,
                });
        },
    );
    let comparator = insert_legacy_summary_run(
        &state,
        "noop-fresh",
        now * 1_000 + 3,
        now - 2_500,
        now - 1_000,
        corrupted + 2,
    );
    let mut files = Vec::new();
    let mut before = Vec::new();
    for (run_id, handle) in [&pipeline, &chat] {
        let snapshot = handle.emitter.snapshot();
        let path = snapshot.out_dir.as_ref().unwrap().join("state.json");
        super::runs::write_state_snapshot(&path, &snapshot)
            .await
            .unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(b"\n\n");
        std::fs::write(&path, &bytes).unwrap();
        files.push((run_id.to_string(), path, bytes));
        before.push((
            run_id.to_string(),
            snapshot.updated_at,
            snapshot.activity_at,
            snapshot.rev,
        ));
    }

    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let ordered_ids = |body: &serde_json::Value| {
        body.as_array()
            .unwrap()
            .iter()
            .map(|row| row["run_id"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    let (status, initial_list) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{initial_list}");
    assert_eq!(
        ordered_ids(&initial_list),
        vec![comparator.0.clone(), chat.0.clone(), pipeline.0.clone()]
    );

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{}/place-proposal", chat.0),
        None,
        serde_json::json!({"node": "chat", "hash": "missing"}),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{}/patch", pipeline.0),
        None,
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    for (run_id, _) in [&pipeline, &chat] {
        let persister = runs_guard(&state.runs)[run_id].persister.clone();
        assert!(persister.flush().await, "persister flush for {run_id}");
    }
    let (status, final_list) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{final_list}");
    assert_eq!(
        ordered_ids(&final_list),
        ordered_ids(&initial_list),
        "error/empty requests must not reorder history: {final_list}"
    );
    for (run_id, updated_at, activity_at, rev) in before {
        let snapshot = lookup(&state, &run_id).unwrap().emitter.snapshot();
        assert_eq!(
            (snapshot.updated_at, snapshot.activity_at, snapshot.rev),
            (updated_at, activity_at, rev),
            "no-op request changed run metadata for {run_id}"
        );
    }
    for (run_id, path, bytes) in files {
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "no-op request rewrote state.json for {run_id}"
        );
    }

    teardown_run_fixtures(&state, vec![pipeline, chat, comparator], dir).await;
}

#[tokio::test]
async fn run_proposal_validates_and_boots_the_edited_flow_end_to_end() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("run-edited-proposal"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let (chat_id, chat_handle) = insert_legacy_run(
        &state,
        "edited-proposal-chat",
        4_200_000_001,
        epoch_secs() - 1_000,
        epoch_secs() - 20,
        "chat",
        |snapshot| {
            snapshot.is_chat = true;
            snapshot.nodes.get_mut("chat").unwrap().proposal = Some(crate::state::FlowProposal {
                raw: "name: original\ntasks:\n  - {id: original, harness: echo, in: original}\n"
                    .into(),
                hash: "edited-hash".into(),
                valid: true,
                errors: vec![],
                warnings: vec![],
                levels: vec![vec!["original".into()]],
                spec: None,
                preview: None,
                turn: Some(1),
                base: None,
                placed_at: None,
                fix_rounds: 0,
                status: crate::state::ProposalStatus::Proposed,
                run_id: None,
                ts: epoch_secs(),
            });
        },
    );
    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");

    // An edited client flow is not trusted: DAG validation rejects it before the
    // proposal CAS claim, leaving the proposal available for correction.
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{chat_id}/run-proposal"),
        None,
        serde_json::json!({
            "node": "chat",
            "hash": "edited-hash",
            "inputs": {},
            "flow": {
                "name": "edited-proposal",
                "tasks": [{"id": "edited", "harness": "echo", "in": "edited", "depends_on": ["missing"]}],
            },
        }),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        runs_guard(&state.runs).len(),
        1,
        "invalid edited flow must not boot"
    );
    assert_eq!(
        chat_handle.emitter.snapshot().nodes["chat"]
            .proposal
            .as_ref()
            .unwrap()
            .status,
        crate::state::ProposalStatus::Proposed,
        "validation failure happens before the proposal is claimed"
    );

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{chat_id}/run-proposal"),
        None,
        serde_json::json!({
            "node": "chat",
            "hash": "edited-hash",
            "inputs": {},
            "flow": {
                "name": "edited-proposal",
                "tasks": [{"id": "edited", "harness": "echo", "in": "edited brief", "depends_on": []}],
            },
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let child_id = body["run_id"].as_str().unwrap().to_string();
    assert_ne!(child_id, chat_id);
    let child_handle = lookup(&state, &child_id).expect("edited flow child run is registered");
    wait_node_status(&child_handle, "edited", TaskStatus::Done).await;
    let child_snapshot = child_handle.emitter.snapshot();
    assert_eq!(child_snapshot.flow_name, "edited-proposal");
    assert!(child_snapshot.nodes.contains_key("edited"));
    assert!(!child_snapshot.nodes.contains_key("original"));
    assert_eq!(
        chat_handle.emitter.snapshot().nodes["chat"]
            .proposal
            .as_ref()
            .unwrap()
            .status,
        crate::state::ProposalStatus::Launched
    );

    teardown_run_fixtures(
        &state,
        vec![(chat_id, chat_handle), (child_id, child_handle)],
        dir,
    )
    .await;
}

#[tokio::test]
async fn corrected_model_rejoins_the_active_level_before_the_join() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("retry-in-level"));
    let flows = dir.join("flows");
    std::fs::create_dir_all(&flows).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: flows.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        r#"
name: retry
default_timeout_secs: 8
watchdog: {retry: 0, nudges: 0, ask: false}
failover: {mode: off}
harnesses:
  probe:
    command: [sh, -c, 'test "$2" != bad || exit 1; while test ! -f "$2"; do sleep 0.02; done; echo result-"$2"', probe]
    model_flag: --model
    prompt_via: stdin
tasks:
  - {id: producer, harness: probe, model: bad, in: produce, optional: true}
  - {id: sibling, harness: probe, model: other, in: wait}
  - {id: join, harness: echo, in: summarize, depends_on: [producer, sibling]}
"#,
    );
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let path = flows.join("retry.yml");
    std::fs::write(&path, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(path.clone()), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    let status = |id: &str| m.emitter.snapshot().nodes[id].status;
    let wait_for = |id: &'static str, wanted| async move {
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            while status(id) != wanted {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("node did not reach expected status");
    };
    wait_for("producer", TaskStatus::Failed).await;
    wait_for("sibling", TaskStatus::Running).await;
    flow.tasks[0].model = Some("fixed".into());
    let request = || {
        Json(RerunReq {
            node: "producer".into(),
            task: Some(serde_json::to_value(&flow.tasks[0]).unwrap()),
            mode: Default::default(),
        })
    };
    let _ack = rerun(State(state.clone()), AxPath(run.clone()), request())
        .await
        .unwrap();
    let duplicate = rerun(State(state.clone()), AxPath(run.clone()), request())
        .await
        .unwrap_err();
    assert_eq!(duplicate.0, StatusCode::CONFLICT);
    std::fs::write(dir.join("other"), "").unwrap();
    wait_for("sibling", TaskStatus::Done).await;
    assert_eq!(status("join"), TaskStatus::Pending);
    std::fs::write(dir.join("fixed"), "").unwrap();
    wait_for("join", TaskStatus::Done).await;
    let snap = m.emitter.snapshot();
    assert!(snap.nodes["join"].output.contains("result-fixed"));
    assert!(snap.nodes["join"].output.contains("result-other"));
    assert_eq!(snap.nodes["producer"].model.as_deref(), Some("fixed"));
    // Corrections persist into the run-owned recovery copy, never back into
    // the saved pipeline: another run booted from the same file keeps its own
    // independent effective graph.
    assert_eq!(
        spec(&std::fs::read_to_string(path).unwrap()).tasks[0]
            .model
            .as_deref(),
        Some("bad"),
        "the saved pipeline is the immutable boot template"
    );
    let run_flow = snap.out_dir.as_ref().unwrap().join("flow.yml");
    assert_eq!(snap.flow_path, run_flow);
    assert_eq!(
        spec(&std::fs::read_to_string(run_flow).unwrap()).tasks[0]
            .model
            .as_deref(),
        Some("fixed")
    );
    wait_for_persisted_snapshot(&m.emitter).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn repaired_producer_requeues_skipped_consumers_for_refresh() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("skipped-stale"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        r#"
name: skipped-stale
default_timeout_secs: 8
watchdog: {retry: 0, nudges: 0, ask: false}
failover: {mode: off}
harnesses:
  probe:
    command: [sh, -c, 'test "$2" != bad || exit 1; echo result-"$2"', probe]
    model_flag: --model
    prompt_via: stdin
tasks:
  - {id: producer, harness: probe, model: bad, in: produce}
  - {id: consumer, harness: echo, in: consume, depends_on: [producer]}
"#,
    );
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let path = dir.join("flows");
    std::fs::create_dir_all(&path).unwrap();
    let path = path.join("skipped.yml");
    std::fs::write(&path, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(path), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    let status = |id: &str| m.emitter.snapshot().nodes[id].status;
    let wait_for = |id: &'static str, wanted| async move {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while status(id) != wanted {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{id} did not reach {wanted:?}"));
    };
    wait_for("producer", TaskStatus::Failed).await;
    wait_for("consumer", TaskStatus::Skipped).await;

    flow.tasks[0].model = Some("fixed".into());
    let _ack = rerun(
        State(state.clone()),
        AxPath(run.clone()),
        Json(RerunReq {
            node: "producer".into(),
            task: Some(serde_json::to_value(&flow.tasks[0]).unwrap()),
            mode: Default::default(),
        }),
    )
    .await
    .unwrap();
    wait_for("producer", TaskStatus::Done).await;
    wait_for("consumer", TaskStatus::Done).await;
    let snap = m.emitter.snapshot();
    assert!(
        snap.nodes["consumer"].output.contains("result-fixed"),
        "consumer output: {}",
        snap.nodes["consumer"].output
    );
    wait_for_persisted_snapshot(&m.emitter).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn rerun_continue_mode_uses_the_handoff_brief() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("rerun-continue"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        "name: continue-mode
watchdog: {retry: 0, nudges: 0, ask: false}
tasks:
  - {id: a, harness: echo, in: say a}
",
    );
    let yaml = spec_to_yaml(&flow).unwrap();
    let path = dir.join("flows");
    std::fs::create_dir_all(&path).unwrap();
    let path = path.join("continue.yml");
    std::fs::write(&path, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(path), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while m.emitter.snapshot().nodes["a"].status != TaskStatus::Done {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("initial echo node finishes");
    assert_eq!(m.emitter.snapshot().nodes["a"].output, "say a");
    let before_continue = m.emitter.read(|st| {
        let node = &st.nodes["a"];
        (
            node.detail_epoch,
            crate::state::compact_node_json(st, node)["detail_version"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    });

    flow.tasks[0].cwd = Some(dir.join("elsewhere"));
    let err = rerun(
        State(state.clone()),
        AxPath(run.clone()),
        Json(RerunReq {
            node: "a".into(),
            task: Some(serde_json::to_value(&flow.tasks[0]).unwrap()),
            mode: RerunMode::Continue,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(
        err.1.contains("use restart to change cwd or workspace"),
        "{err:?}"
    );
    assert_eq!(
        m.emitter.snapshot().nodes["a"].status,
        TaskStatus::Done,
        "a rejected continuation must not claim or mutate the node"
    );
    flow.tasks[0].cwd = None;

    let _ack = rerun(
        State(state.clone()),
        AxPath(run.clone()),
        Json(RerunReq {
            node: "a".into(),
            task: None,
            mode: RerunMode::Continue,
        }),
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while m.emitter.snapshot().nodes["a"].status != TaskStatus::Done {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("continuation echo node finishes");
    let out = &m.emitter.snapshot().nodes["a"].output;
    assert!(out.contains("# Zori continuation handoff"), "{out}");
    assert!(out.contains("Previous final or partial output"), "{out}");
    assert!(out.contains("say a"), "{out}");
    let after_continue = m.emitter.read(|st| {
        let node = &st.nodes["a"];
        let compact = crate::state::compact_node_json(st, node);
        (
            node.detail_epoch,
            compact["detail_version"].as_str().unwrap().to_owned(),
            compact["detail_epoch"].as_u64().unwrap(),
        )
    });
    assert!(
        after_continue.0 > before_continue.0,
        "a continue rerun rewrites transcript/output and must invalidate lazy detail cursors"
    );
    assert_ne!(after_continue.1, before_continue.1);
    assert_eq!(after_continue.2, after_continue.0);
    wait_for_persisted_snapshot(&m.emitter).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn update_node_edits_only_pending_config_and_persists_run_flow() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("pending-update"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        // Deliberately NOT the source YAML's directory: an operator edit must
        // never rewrite arbitrary user/repo flow files, so the durable copy
        // belongs in the run directory.
        flows_root: dir.join("builder-flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        r#"
name: pending-update
default_timeout_secs: 8
watchdog: {retry: 0, nudges: 0, ask: false}
harnesses:
  probe:
    command: [sh, -c, 'while test ! -f "$2"; do sleep 0.02; done; cat; echo result-"$2"', probe]
    model_flag: --model
    prompt_via: stdin
  probe2:
    command: [sh, -c, 'while test ! -f "$2"; do sleep 0.02; done; cat; echo result-"$2"', probe]
    model_flag: --model
    prompt_via: stdin
tasks:
  - {id: producer, harness: probe, model: rootblocker, in: produce}
  - {id: target, harness: probe, model: oldmodel, in: original brief, out: original output, depends_on: [producer]}
"#,
    );
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let source = dir.join("external-pipeline.yml");
    std::fs::write(&source, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(source.clone()), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    let status = |id: &str| m.emitter.snapshot().nodes[id].status;
    let wait_for = |id: &'static str, wanted| async move {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while status(id) != wanted {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{id} did not reach {wanted:?}"));
    };
    wait_for("producer", TaskStatus::Running).await;
    assert_eq!(status("target"), TaskStatus::Pending);

    let mut invalid_input = flow.tasks[1].clone();
    invalid_input.in_field = "use ${inputs.missing}".into();
    let err = update_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(UpdateNodeReq {
            node: "target".into(),
            task: serde_json::to_value(&invalid_input).unwrap(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.contains("${inputs.missing}"), "{}", err.1);

    let before_update = m.emitter.read(|st| {
        let node = &st.nodes["target"];
        (
            node.detail_epoch,
            crate::state::compact_node_json(st, node)["detail_version"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    });
    let mut edited = flow.tasks[1].clone();
    edited.harness = "probe2".into();
    edited.model = Some("fixed".into());
    edited.in_field = "updated brief".into();
    edited.out = Some("concise fixed result".into());
    edited.timeout_secs = Some(7);
    let edited_json = serde_json::to_value(&edited).unwrap();
    let mut revisions = m.emitter.subscribe();
    let Json(ack) = update_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(UpdateNodeReq {
            node: "target".into(),
            task: edited_json.clone(),
        }),
    )
    .await
    .unwrap();
    assert!(
        revisions.try_recv().unwrap().urgent,
        "pending execution-config edits are semantic compact/persistence changes"
    );
    assert!(
        revisions.try_recv().unwrap().urgent,
        "repointing recovery at the run-owned flow is also semantic"
    );
    assert_eq!(ack.nodes["target"].status, TaskStatus::Pending);
    assert_eq!(ack.nodes["target"].model.as_deref(), Some("fixed"));
    assert_eq!(ack.nodes["target"].harness, "probe2");
    let after_update = m.emitter.read(|st| {
        let node = &st.nodes["target"];
        let compact = crate::state::compact_node_json(st, node);
        (
            node.detail_epoch,
            compact["detail_version"].as_str().unwrap().to_owned(),
            compact["harness"].as_str().unwrap().to_owned(),
            compact["model"].as_str().unwrap().to_owned(),
        )
    });
    assert_eq!(
        after_update.0, before_update.0,
        "editing pending config does not rewrite any lazy transcript/output payload"
    );
    assert_eq!(
        after_update.1, before_update.1,
        "detail_version is payload-specific; config metadata already rides every compact frame"
    );
    assert_eq!(
        (after_update.2.as_str(), after_update.3.as_str()),
        ("probe2", "fixed")
    );

    // Topology is still immutable through this endpoint.
    let mut topology = edited.clone();
    topology.depends_on.clear();
    let err = update_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(UpdateNodeReq {
            node: "target".into(),
            task: serde_json::to_value(&topology).unwrap(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);

    // The source pipeline is untouched; the effective edit is durable in the
    // run-owned flow file and the snapshot now points at that copy.
    assert_eq!(
        spec(&std::fs::read_to_string(&source).unwrap()).tasks[1]
            .model
            .as_deref(),
        Some("oldmodel"),
        "external source YAML must not be rewritten"
    );
    let snap = m.emitter.snapshot();
    let run_flow_path = snap.out_dir.as_ref().unwrap().join("flow.yml");
    assert_eq!(snap.flow_path, run_flow_path);
    let persisted = spec(&std::fs::read_to_string(&run_flow_path).unwrap());
    assert_eq!(persisted.tasks[1].harness, "probe2");
    assert_eq!(persisted.tasks[1].model.as_deref(), Some("fixed"));
    assert_eq!(persisted.tasks[1].in_field, "updated brief");

    std::fs::write(dir.join("rootblocker"), "").unwrap();
    wait_for("producer", TaskStatus::Done).await;
    wait_for("target", TaskStatus::Running).await;
    let err = update_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(UpdateNodeReq {
            node: "target".into(),
            task: edited_json,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::CONFLICT);
    assert!(err.1.contains("not pending"), "{}", err.1);

    std::fs::write(dir.join("fixed"), "").unwrap();
    wait_for("target", TaskStatus::Done).await;
    let out = &m.emitter.snapshot().nodes["target"].output;
    assert!(out.contains("updated brief"), "output: {out}");
    assert!(out.contains("concise fixed result"), "output: {out}");
    assert!(out.contains("result-fixed"), "output: {out}");
    assert!(!out.contains("original brief"), "output: {out}");
    wait_for_persisted_snapshot(&m.emitter).await;
    m.tracked.stop_run();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn update_node_repairs_skipped_by_narrowing_dependencies_and_brief_atomically() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("skipped-update"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let script = dir.join("fail-producer.sh");
    std::fs::write(
        &script,
        "#!/bin/sh
cat >/dev/null
printf 'producer failed\\n' >&2
exit 7
",
    )
    .unwrap();
    let mut flow = spec(&format!(
        r#"
name: skipped-update
default_timeout_secs: 8
watchdog: {{retry: 0, nudges: 0, ask: false}}
failover: {{mode: off}}
harnesses:
  failer:
    command: [sh, "{script}"]
    prompt_via: stdin
tasks:
  - {{id: producer, harness: failer, in: produce}}
  - {{id: consumer, harness: echo, in: "use ${{steps.producer.output}}", depends_on: [producer]}}
"#,
        script = script.display()
    ));
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let source = dir.join("flow.yml");
    std::fs::write(&source, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(source), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    let emitter = m.emitter.clone();
    let wait_for = |id: &'static str, wanted: TaskStatus| {
        let emitter = emitter.clone();
        async move {
            tokio::time::timeout(std::time::Duration::from_secs(6), async {
                while emitter.snapshot().nodes[id].status != wanted {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{id} did not reach {wanted:?}"));
        }
    };
    wait_for("producer", TaskStatus::Failed).await;
    wait_for("consumer", TaskStatus::Skipped).await;

    let mut bad = flow.tasks[1].clone();
    bad.depends_on.clear();
    let err = update_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(UpdateNodeReq {
            node: "consumer".into(),
            task: serde_json::to_value(&bad).unwrap(),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(
        err.1.contains("remains after its dependency was removed"),
        "{}",
        err.1
    );
    assert_eq!(
        m.emitter.snapshot().nodes["consumer"].status,
        TaskStatus::Skipped
    );

    let mut fixed = flow.tasks[1].clone();
    fixed.depends_on.clear();
    fixed.in_field = "independent repaired brief".into();
    let Json(_ack) = update_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(UpdateNodeReq {
            node: "consumer".into(),
            task: serde_json::to_value(&fixed).unwrap(),
        }),
    )
    .await
    .unwrap();
    assert_ne!(
        m.emitter.snapshot().nodes["consumer"].status,
        TaskStatus::Skipped,
        "the successful repair returns the node to admission"
    );
    wait_for("consumer", TaskStatus::Done).await;
    let snap = m.emitter.snapshot();
    assert!(snap.nodes["consumer"].depends_on.is_empty());
    assert!(snap.nodes["consumer"]
        .output
        .contains("independent repaired brief"));

    let persisted =
        spec(&std::fs::read_to_string(snap.out_dir.as_ref().unwrap().join("flow.yml")).unwrap());
    assert!(persisted.tasks[1].depends_on.is_empty());
    assert_eq!(persisted.tasks[1].in_field, "independent repaired brief");
    drop(emitter);
    teardown_run_fixtures(&state, vec![(run, m)], dir).await;
}

#[tokio::test]
async fn unblock_endpoint_persists_allow_missing_and_runs_with_placeholder() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("skipped-unblock"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let script = dir.join("fail-producer.sh");
    std::fs::write(
        &script,
        "#!/bin/sh
cat >/dev/null
printf 'producer failed\\n' >&2
exit 7
",
    )
    .unwrap();
    let mut flow = spec(&format!(
        r#"
name: skipped-unblock
default_timeout_secs: 8
watchdog: {{retry: 0, nudges: 0, ask: false}}
failover: {{mode: off}}
harnesses:
  failer:
    command: [sh, "{script}"]
    prompt_via: stdin
tasks:
  - {{id: producer, harness: failer, in: produce}}
  - {{id: consumer, harness: echo, in: "use ${{steps.producer.output}}", depends_on: [producer]}}
"#,
        script = script.display()
    ));
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let source = dir.join("flow.yml");
    std::fs::write(&source, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(source), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        while m.emitter.snapshot().nodes["consumer"].status != TaskStatus::Skipped {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("consumer settles skipped");

    let err = unblock_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(crate::ui::control::UnblockReq {
            node: "consumer".into(),
            without: vec!["ghost".into()],
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::BAD_REQUEST);
    assert!(err.1.starts_with("not_a_dependency:"), "{}", err.1);

    let flow_path = m
        .emitter
        .snapshot()
        .out_dir
        .as_ref()
        .expect("run artifact dir")
        .join("flow.yml");
    if flow_path.is_file() {
        std::fs::remove_file(&flow_path).unwrap();
    }
    std::fs::create_dir(&flow_path).unwrap();
    let err = unblock_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(crate::ui::control::UnblockReq {
            node: "consumer".into(),
            without: vec!["producer".into()],
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.0, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        m.emitter.snapshot().nodes["consumer"].status,
        TaskStatus::Skipped,
        "a failed flow write must not apply the in-memory unblock"
    );
    assert!(
        m.tracked.effective_flow().tasks[1].allow_missing.is_empty(),
        "a failed flow write must not apply the task override"
    );
    std::fs::remove_dir(&flow_path).unwrap();

    let Json(_ack) = unblock_node(
        State(state.clone()),
        AxPath(run.clone()),
        Json(crate::ui::control::UnblockReq {
            node: "consumer".into(),
            without: vec!["producer".into()],
        }),
    )
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        while m.emitter.snapshot().nodes["consumer"].status != TaskStatus::Done {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("unblocked consumer finishes");
    let snap = m.emitter.snapshot();
    assert!(
        snap.nodes["consumer"]
            .output
            .contains("step 'producer' did not complete"),
        "output: {}",
        snap.nodes["consumer"].output
    );
    let persisted =
        spec(&std::fs::read_to_string(snap.out_dir.as_ref().unwrap().join("flow.yml")).unwrap());
    assert_eq!(
        persisted.tasks[1].allow_missing,
        vec!["producer".to_string()]
    );
    teardown_run_fixtures(&state, vec![(run, m)], dir).await;
}

#[tokio::test]
async fn rerun_fix_from_external_flow_persists_without_deadlocking() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("external-rerun"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        // The boot source deliberately lives outside both zori-owned roots: the
        // edit must move into `<run>/flow.yml`, which is the path that used to
        // re-enter the admission mutex while the rerun edit still held it.
        flows_root: dir.join("builder-flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        "name: external-rerun\nwatchdog: {retry: 0, nudges: 0, ask: false}\ntasks:\n  - {id: work, harness: echo, in: original brief}\n",
    );
    let yaml = spec_to_yaml(&flow).unwrap();
    let source = dir.join("external-pipeline.yml");
    std::fs::write(&source, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(source.clone()), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        while m.emitter.snapshot().nodes["work"].status != TaskStatus::Done {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("initial echo node finishes");

    flow.tasks[0].in_field = "corrected brief".into();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        rerun(
            State(state.clone()),
            AxPath(run.clone()),
            Json(RerunReq {
                node: "work".into(),
                task: Some(serde_json::to_value(&flow.tasks[0]).unwrap()),
                mode: RerunMode::Restart,
            }),
        ),
    )
    .await
    .expect("rerun with an external source must not deadlock on the admission lock")
    .unwrap();
    assert_eq!(response.0.nodes["work"].status, TaskStatus::Queued);

    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        while m.emitter.snapshot().nodes["work"].output != "corrected brief"
            || m.emitter.snapshot().nodes["work"].status != TaskStatus::Done
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("corrected echo rerun finishes");
    let snap = m.emitter.snapshot();
    let run_flow = snap.out_dir.as_ref().unwrap().join("flow.yml");
    assert_eq!(snap.flow_path, run_flow);
    assert_eq!(
        spec(&std::fs::read_to_string(&run_flow).unwrap()).tasks[0].in_field,
        "corrected brief"
    );
    assert_eq!(
        spec(&std::fs::read_to_string(&source).unwrap()).tasks[0].in_field,
        "original brief",
        "external source YAML must remain untouched"
    );
    wait_for_persisted_snapshot(&m.emitter).await;
    m.tracked.stop_run();
    std::fs::remove_dir_all(dir).unwrap();
}

// Two runs booted from one saved pipeline must not share their recovery
// graph. A pending-node correction in either run is snapshotted beside that
// run; the source YAML remains the immutable boot template.
#[tokio::test]
async fn update_node_persists_independent_run_flows_for_one_source_yaml() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("shared-flow-runs"));
    let flows = dir.join("flows");
    std::fs::create_dir_all(&flows).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: flows.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        r#"
name: shared-source
default_timeout_secs: 8
watchdog: {retry: 0, nudges: 0, ask: false}
harnesses:
  probe:
    command: [sh, -c, 'while test ! -f "$2"; do sleep 0.02; done; cat; echo result-"$2"', probe]
    model_flag: --model
    prompt_via: stdin
tasks:
  - {id: producer, harness: probe, model: rootblocker, in: produce}
  - {id: target, harness: probe, model: oldmodel, in: original brief, depends_on: [producer]}
"#,
    );
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let source = flows.join("shared.yml");
    std::fs::write(&source, &yaml).unwrap();
    let run_a = boot_flow(state.clone(), &yaml, Some(source.clone()), vec![], None)
        .await
        .unwrap();
    let run_b = boot_flow(state.clone(), &yaml, Some(source.clone()), vec![], None)
        .await
        .unwrap();
    let ma = lookup(&state, &run_a).unwrap();
    let mb = lookup(&state, &run_b).unwrap();
    for m in [&ma, &mb] {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while m.emitter.snapshot().nodes["producer"].status != TaskStatus::Running {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("producer starts and blocks on its gate");
        assert_eq!(
            m.emitter.snapshot().nodes["target"].status,
            TaskStatus::Pending
        );
    }

    for (m, run, text) in [
        (&ma, &run_a, "first correction"),
        (&mb, &run_b, "second correction"),
    ] {
        let mut edited = flow.tasks[1].clone();
        edited.in_field = text.into();
        let _ack = update_node(
            State(state.clone()),
            AxPath(run.clone()),
            Json(UpdateNodeReq {
                node: "target".into(),
                task: serde_json::to_value(&edited).unwrap(),
            }),
        )
        .await
        .unwrap();
        let snap = m.emitter.snapshot();
        let run_flow = snap.out_dir.as_ref().unwrap().join("flow.yml");
        assert_eq!(
            snap.flow_path, run_flow,
            "every edit repoints to the run-owned copy"
        );
        let persisted = spec(&std::fs::read_to_string(&run_flow).unwrap());
        assert_eq!(persisted.tasks[1].in_field, text);
    }
    assert_ne!(
        ma.emitter.snapshot().flow_path,
        mb.emitter.snapshot().flow_path,
        "the two runs must not share one recovery file"
    );
    assert_eq!(
        spec(&std::fs::read_to_string(&source).unwrap()).tasks[1].in_field,
        "original brief",
        "the shared saved pipeline is never rewritten"
    );
    assert_eq!(
        spec(&std::fs::read_to_string(ma.emitter.snapshot().flow_path.clone()).unwrap()).tasks[1]
            .in_field,
        "first correction"
    );
    assert_eq!(
        spec(&std::fs::read_to_string(mb.emitter.snapshot().flow_path.clone()).unwrap()).tasks[1]
            .in_field,
        "second correction"
    );

    for m in [&ma, &mb] {
        m.tracked.stop_run();
    }
    // The stop propagates asynchronously through the driver tasks; the
    // persistence check must compare against the settled state, not a
    // mid-shutdown capture that the persister rightly never writes.
    for m in [&ma, &mb] {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let snap = m.emitter.snapshot();
                if snap.nodes.values().all(|n| n.status.is_terminal()) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("stop settles every node");
    }
    wait_for_persisted_snapshot(&ma.emitter).await;
    wait_for_persisted_snapshot(&mb.emitter).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn manual_reruns_overlap_and_live_nodes_use_the_same_slots() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("manual-admission"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        r#"
name: admission
max_parallel: 2
default_timeout_secs: 10
watchdog: {retry: 0, nudges: 0, ask: false}
harnesses:
  probe:
    command: [sh, -c, 'while test -f armed && test ! -f "$2"; do sleep 0.02; done; echo result', probe]
    model_flag: --model
    prompt_via: stdin
    transcript_chat: true
tasks:
  - {id: a, harness: probe, model: a, in: first}
  - {id: b, harness: probe, model: b, in: second}
  - {id: c, harness: probe, model: c, in: third}
"#,
    );
    flow.cwd = Some(dir.clone());
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let path = dir.join("admission.yml");
    std::fs::write(&path, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(path), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    let wait_for = |id: &'static str, status| {
        let emitter = m.emitter.clone();
        async move {
            let mut rx = emitter.subscribe();
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while emitter
                    .snapshot()
                    .nodes
                    .get(id)
                    .is_none_or(|n| n.status != status)
                {
                    let _ = rx.recv().await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{id} did not become {status:?}"));
        }
    };

    wait_for("a", TaskStatus::Done).await;
    wait_for("b", TaskStatus::Done).await;
    wait_for("c", TaskStatus::Done).await;
    std::fs::write(dir.join("armed"), "").unwrap();
    let rerun_node = |node: &str| {
        rerun(
            State(state.clone()),
            AxPath(run.clone()),
            Json(RerunReq {
                node: node.into(),
                task: None,
                mode: Default::default(),
            }),
        )
    };
    let Json(ack) = rerun_node("a").await.unwrap();
    assert_eq!(ack.nodes["a"].status, TaskStatus::Queued);
    assert_eq!(ack.nodes["a"].attempts.len(), 1);
    assert_eq!(ack.nodes["a"].finished_at, None);
    let _ack = rerun_node("b").await.unwrap();
    wait_for("a", TaskStatus::Running).await;
    wait_for("b", TaskStatus::Running).await;

    let Json(steer_ack) = steer(
        State(state.clone()),
        AxPath(run.clone()),
        Json(serde_json::from_value(json!({"node": "c", "text": "Continue"})).unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(steer_ack.nodes["c"].status, TaskStatus::Queued);
    assert_eq!(steer_ack.nodes["c"].attempts.len(), 1);
    assert!(
        steer_ack.nodes["c"].output.contains("result"),
        "legacy mutation ACKs hydrate journaled terminal output"
    );
    let _ack = patch_graph(
        State(state.clone()),
        AxPath(run.clone()),
        Json(
            serde_json::from_value(
                json!({"add": [{"id": "live", "harness": "echo", "in": "added"}]}),
            )
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    wait_for("live", TaskStatus::Queued).await;
    let queued = m.emitter.snapshot();
    assert_eq!(queued.nodes["live"].started_at, None);
    assert_eq!(queued.nodes["live"].finished_at, None);
    assert!(queued.nodes["live"].attempts.is_empty());
    assert_eq!(queued.nodes["c"].status, TaskStatus::Queued);

    std::fs::write(dir.join("a"), "").unwrap();
    wait_for("c", TaskStatus::Running).await;
    std::fs::write(dir.join("c"), "").unwrap();
    wait_for("c", TaskStatus::Done).await;
    wait_for("live", TaskStatus::Done).await;
    assert_eq!(m.emitter.snapshot().nodes["b"].status, TaskStatus::Running);
    std::fs::write(dir.join("b"), "").unwrap();
    wait_for("b", TaskStatus::Done).await;
    wait_for_persisted_snapshot(&m.emitter).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn reloaded_pending_descendants_allow_retry_of_failed_root() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("reload-retry"));
    let run_dir = dir.join("gate-1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let flow_path = dir.join("flow.yml");
    std::fs::write(
        &flow_path,
        r#"
name: recovered
tasks:
  - {id: a, harness: echo, in: root}
  - {id: b, harness: echo, in: middle, depends_on: [a]}
  - {id: c, harness: echo, in: end, depends_on: [b]}
"#,
    )
    .unwrap();
    let mut snapshot =
        gate_emitter([TaskStatus::Failed, TaskStatus::Pending, TaskStatus::Pending]).snapshot();
    snapshot.flow_path = flow_path;
    snapshot.out_dir = Some(run_dir.clone());
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.clone(),
        flows_root: dir.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let id = load_run(state.clone(), &run_dir).await.unwrap();
    let em = lookup(&state, &id).unwrap().emitter;
    assert_eq!(em.snapshot().nodes["b"].status, TaskStatus::Stale);
    assert_eq!(em.snapshot().nodes["c"].status, TaskStatus::Stale);
    claim_node(&em, "a", NodeAction::Rerun).unwrap();
    wait_for_persisted_snapshot(&em).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn copied_legacy_run_migrates_journal_under_the_locked_copy() {
    let root = std::env::temp_dir().join(crate::artifacts::new_run_id("copy-run-binding"));
    let copy_root = root.join("runs");
    let original_root = root.join("original");
    let run_id = "copied-run".to_string();
    let original_dir = original_root.join(&run_id);
    let copy_dir = copy_root.join(&run_id);
    std::fs::create_dir_all(&original_dir).unwrap();
    std::fs::create_dir_all(&copy_dir).unwrap();
    let flow = "name: copied\ntasks:\n  - {id: a, harness: echo, in: hi}\n";
    std::fs::write(copy_dir.join("flow.yml"), flow).unwrap();

    let mut legacy = RunState::new(
        run_id.clone(),
        "copied".into(),
        original_dir.join("flow.yml"),
        Some(original_dir.clone()),
        vec![vec!["a".into()]],
        &[("a".into(), "echo".into(), None, false, vec![])],
    );
    legacy.status = crate::state::RunStatus::Completed;
    let node = legacy.nodes.get_mut("a").unwrap();
    node.status = TaskStatus::Done;
    node.output = format!("{}COPY-TAIL", "x".repeat(30_000));
    node.turns.push(crate::state::Turn {
        role: crate::state::Role::Agent,
        text: "copied transcript".into(),
        ts: 1,
    });
    let bytes = serde_json::to_vec_pretty(&legacy).unwrap();
    std::fs::write(original_dir.join("state.json"), &bytes).unwrap();
    std::fs::write(copy_dir.join("state.json"), &bytes).unwrap();

    let state = orchestration_test_state(&root);
    let loaded = load_run(state.clone(), &copy_dir).await.unwrap();
    assert_eq!(loaded, run_id);
    assert!(
        copy_dir.join("tasks/a/activity.jsonl").is_file(),
        "migration writes the journal inside the opened copy"
    );
    assert!(
        !original_dir.join("tasks/a/activity.jsonl").exists(),
        "the original run named by the stale embedded out_dir is never touched"
    );
    let handle = lookup(&state, &run_id).unwrap();
    assert!(
        handle.emitter.snapshot().nodes["a"]
            .output
            .ends_with("COPY-TAIL"),
        "the copy hydrates its own journal rather than the original directory"
    );
    unload_run(&state, &run_id, handle).await;

    // Same binding when the original directory no longer exists at all: the
    // embedded provenance is ignored rather than recreated or consulted.
    let missing_id = "copied-missing-original".to_string();
    let missing_original = original_root.join(&missing_id);
    let missing_copy = copy_root.join(&missing_id);
    std::fs::create_dir_all(&missing_copy).unwrap();
    std::fs::write(missing_copy.join("flow.yml"), flow).unwrap();
    legacy.run_id = missing_id.clone();
    legacy.out_dir = Some(missing_original.clone());
    std::fs::write(
        missing_copy.join("state.json"),
        serde_json::to_vec_pretty(&legacy).unwrap(),
    )
    .unwrap();
    let loaded = load_run(state.clone(), &missing_copy).await.unwrap();
    assert_eq!(loaded, missing_id);
    assert!(missing_copy.join("tasks/a/activity.jsonl").is_file());
    assert!(!missing_original.exists());
    let handle = lookup(&state, &missing_id).unwrap();
    assert!(handle.emitter.snapshot().nodes["a"]
        .output
        .ends_with("COPY-TAIL"));
    unload_run(&state, &missing_id, handle).await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn recovery_read_failure_preserves_journal_reference_until_access_returns() {
    let root = std::env::temp_dir().join(crate::artifacts::new_run_id("recovery-hydrate-failure"));
    let run_id = "recover-journal".to_string();
    let run_dir = root.join("runs").join(&run_id);
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(
        run_dir.join("flow.yml"),
        "name: recover\ntasks:\n  - {id: a, harness: echo, in: hi}\n",
    )
    .unwrap();
    let mut initial = RunState::new(
        run_id.clone(),
        "recover".into(),
        run_dir.join("flow.yml"),
        Some(run_dir.clone()),
        vec![vec!["a".into()]],
        &[("a".into(), "echo".into(), None, false, vec![])],
    );
    initial.status = crate::state::RunStatus::Running;
    let emitter = crate::state::Emitter::new(initial);
    let _ = emitter.mutate_node_detail("a", |node| {
        node.replace_output("trusted output".to_owned());
        node.replace_stderr("trusted diagnostic".to_owned());
    });
    emitter.set_status("a", TaskStatus::Running);
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec_pretty(&emitter.persistence_snapshot()).unwrap(),
    )
    .unwrap();
    drop(emitter);

    let journal = run_dir.join("tasks/a/activity.jsonl");
    let saved = run_dir.join("tasks/a/activity.saved");
    std::fs::rename(&journal, &saved).unwrap();
    let state = orchestration_test_state(&root);
    let loaded = load_run(state.clone(), &run_dir).await.unwrap();
    assert_eq!(loaded, run_id);
    let handle = lookup(&state, &run_id).unwrap();
    handle.emitter.read(|st| {
        let node = &st.nodes["a"];
        assert_eq!(node.status, TaskStatus::Stale);
        assert!(
            !node.stderr.contains("interrupted by zori shutdown"),
            "recovery must not fabricate authoritative inline detail after a read error: {:?}",
            node.stderr
        );
        assert!(
            node.detail.as_ref().unwrap().synced,
            "the compact metadata remains the last trusted journal reference"
        );
    });

    std::fs::rename(&saved, &journal).unwrap();
    handle
        .emitter
        .mutate_node_detail("a", |node| {
            node.replace_output("trusted output recovered".to_owned());
        })
        .unwrap();
    let full = handle.emitter.snapshot();
    assert_eq!(full.nodes["a"].output, "trusted output recovered");
    assert_eq!(full.nodes["a"].stderr, "trusted diagnostic");
    unload_run(&state, &run_id, handle).await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn terminal_reload_starts_with_bounded_detail_and_hydrates_api_on_demand() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("reload-lazy-detail"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: reload-lazy-detail
cwd: __CWD__
tasks:
  - {id: a, harness: echo, in: hi}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "a", TaskStatus::Done).await;
    let large = format!("{}LAZY-TAIL", "x".repeat(80_000));
    let _ = m.emitter.mutate_node_detail("a", |n| {
        n.replace_output(large.clone());
        n.replace_stderr(format!("{}STDERR-TAIL", "e".repeat(40_000)));
        n.push_thought(format!("{}THOUGHT-SECRET", "t".repeat(30_000)));
        let tool = n.push_tool_call(crate::state::ToolCallNode {
            id: "tool-large".into(),
            title: Some("shell".into()),
            kind: None,
            status: Some("done".into()),
            exit_code: Some(0),
            output: String::new(),
            ts: 1,
        });
        n.append_tool_output(tool, &format!("{}TOOL-SECRET", "q".repeat(30_000)));
    });
    wait_for_persisted_snapshot(&m.emitter).await;
    let run_dir = m.emitter.read(|st| st.out_dir.clone().expect("run dir"));
    let state_bytes = std::fs::read(run_dir.join("state.json")).unwrap();
    assert!(
        state_bytes.len() < 20_000,
        "persisted terminal state stays bounded: {} bytes",
        state_bytes.len()
    );
    unload_run(&state, &run, m).await;

    let reloaded_id = load_run(state.clone(), &run_dir).await.unwrap();
    assert_eq!(reloaded_id, run);
    let reloaded = lookup(&state, &run).unwrap();
    reloaded.emitter.read(|st| {
        let node = &st.nodes["a"];
        assert!(node.turns.is_empty(), "terminal transcript is lazy");
        assert!(node.output.is_empty(), "terminal output is lazy");
        assert!(node.stderr.is_empty(), "terminal stderr is lazy");
        let meta = node.detail.as_ref().expect("journal metadata");
        assert!(meta.synced);
        assert_eq!(meta.output_bytes, large.len());
        assert_eq!(meta.turns, 1);
    });

    let base = format!("http://{}", spawn_test_server(state.clone()).await);
    let (status, rows) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{rows}");
    assert!(
        !rows.to_string().contains("LAZY-TAIL"),
        "run listing uses bounded metadata only"
    );
    let (status, detail) = get_json(&base, &format!("/api/runs/{run}/nodes/a/details"), None).await;
    assert_eq!(status, 200, "{detail}");
    assert!(
        detail["output"].as_str().unwrap().ends_with("LAZY-TAIL"),
        "lazy detail hydrates the journal on demand"
    );
    assert!(
        detail["stderr"].as_str().unwrap().ends_with("STDERR-TAIL"),
        "lazy stderr hydrates the journal on demand"
    );
    assert!(
        !detail.to_string().contains("THOUGHT-SECRET")
            && !detail.to_string().contains("TOOL-SECRET"),
        "the lazy browser detail channel does not materialize raw ACP thought/tool payloads"
    );
    reloaded.emitter.read(|st| {
        assert!(
            st.nodes["a"].output.is_empty()
                && st.nodes["a"].turns.is_empty()
                && st.nodes["a"].thoughts.is_empty()
                && st.nodes["a"].tool_calls.is_empty(),
            "lazy reads hydrate a response clone, never authoritative terminal memory"
        );
    });
    let (status, transcript) =
        get_json(&base, &format!("/api/runs/{run}/transcript/a"), None).await;
    assert_eq!(
        status, 200,
        "transcript compatibility endpoint: {transcript}"
    );
    assert_eq!(
        transcript["turns"].as_array().unwrap().len(),
        1,
        "the legacy transcript endpoint hydrates journal-backed turns"
    );
    let (status, full) = get_json(&base, &format!("/api/runs/{run}"), None).await;
    assert_eq!(status, 200, "full compatibility endpoint: {full}");
    assert!(
        full["nodes"]["a"]["output"]
            .as_str()
            .unwrap()
            .ends_with("LAZY-TAIL"),
        "the legacy full-state API still returns the complete payload"
    );
    let (status, ack) = post_json(&base, &format!("/api/runs/{run}/stop"), None, json!({})).await;
    assert_eq!(status, 200, "no-op terminal stop acknowledgement: {ack}");
    assert!(
        ack["nodes"]["a"]["output"]
            .as_str()
            .unwrap()
            .ends_with("LAZY-TAIL")
            && ack["nodes"]["a"]["stderr"]
                .as_str()
                .unwrap()
                .ends_with("STDERR-TAIL")
            && ack["nodes"]["a"]["turns"].as_array().unwrap().len() == 1,
        "legacy mutation acknowledgements remain hydrated RunState responses"
    );

    let journal = run_dir.join("tasks/a/activity.jsonl");
    let missing = run_dir.join("tasks/a/activity.jsonl.missing");
    std::fs::rename(&journal, &missing).unwrap();
    let (status, error) = post_json(&base, &format!("/api/runs/{run}/stop"), None, json!({})).await;
    assert_eq!(
        status, 500,
        "a legacy mutation acknowledgement must not fabricate empty detail: {error}"
    );
    let (status, error) = get_json(&base, &format!("/api/runs/{run}"), None).await;
    assert_eq!(
        status, 500,
        "the legacy full-state endpoint must not fabricate empty detail: {error}"
    );
    let (status, error) = post_json(
        &base,
        &format!("/api/runs/{run}/rerun"),
        None,
        json!({"node":"a"}),
    )
    .await;
    assert_eq!(
        status, 500,
        "strict ACK hydration must fail before the rerun claim: {error}"
    );
    reloaded.emitter.read(|st| {
        assert_eq!(
            st.nodes["a"].status,
            TaskStatus::Done,
            "failed ACK hydration must not strand the node in Queued"
        );
    });
    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        move || {
            let response = test_http_agent()
                .get(&format!("{base}/api/runs/{run}/events"))
                .call()
                .unwrap();
            assert_eq!(
                response.status(),
                500,
                "legacy SSE must fail before its first fabricated frame"
            );
        }
    })
    .await
    .unwrap();
    let (status, error) = get_json(&base, &format!("/api/runs/{run}/transcript/a"), None).await;
    assert_eq!(
        status, 500,
        "a payload-required transcript must not fabricate empty turns: {error}"
    );
    std::fs::rename(&missing, &journal).unwrap();

    unload_run(&state, &run, reloaded).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn recovery_cancellation_is_persisted_and_not_repeated_on_reload() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("reload-cancel-action"));
    let run_id = "recovery-1000".to_string();
    let run_dir = dir.join("runs").join(&run_id);
    std::fs::create_dir_all(&run_dir).unwrap();
    let flow_path = run_dir.join("flow.yml");
    std::fs::write(
        &flow_path,
        "name: recovery\ntasks:\n  - {id: a, harness: echo, in: root}\n",
    )
    .unwrap();
    let mut snapshot = RunState::new(
        run_id.clone(),
        "recovery".into(),
        flow_path,
        Some(run_dir.clone()),
        vec![vec!["a".into()]],
        &[("a".into(), "echo".into(), None, false, vec![])],
    );
    snapshot.created_at = 100;
    snapshot.updated_at = 200;
    snapshot.activity_at = None;
    snapshot.status = crate::state::RunStatus::Stopped;
    let node = snapshot.nodes.get_mut("a").unwrap();
    node.status = TaskStatus::Stale;
    node.recovered_at = Some(150);
    node.finished_at = Some(150);
    snapshot.pending_actions.push(crate::state::PendingAction {
        id: "act-recovery".into(),
        status: crate::state::PendingActionStatus::Pending,
        requested_by: "a".into(),
        reason: None,
        created_at: 160,
        resolved_at: None,
        resolution: None,
        payload: crate::state::PendingActionKind::Spawn {
            task: Box::new(serde_yaml::from_str("id: helper\nharness: echo\nin: help\n").unwrap()),
            depth: 1,
            review_round: 0,
            held_downstream: vec![],
        },
    });
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec_pretty(&snapshot).unwrap(),
    )
    .unwrap();
    let state = orchestration_test_state(&dir);

    let first_id = load_run(state.clone(), &run_dir).await.unwrap();
    assert_eq!(first_id, run_id);
    let first_handle = lookup(&state, &run_id).unwrap();
    let first = first_handle.emitter.snapshot();
    assert_eq!(
        first.pending_actions[0].status,
        crate::state::PendingActionStatus::Cancelled
    );
    let resolved_at = first.pending_actions[0].resolved_at.unwrap();
    assert_eq!(first.activity_at, Some(resolved_at));
    let persisted_first: RunState =
        serde_json::from_slice(&std::fs::read(run_dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(
        persisted_first.pending_actions[0].status,
        crate::state::PendingActionStatus::Cancelled,
        "the recovery cancellation must reach disk before shutdown"
    );
    assert_eq!(
        persisted_first.pending_actions[0].resolved_at,
        Some(resolved_at)
    );
    assert_eq!(persisted_first.activity_at, Some(resolved_at));
    let canonical_after_first = std::fs::read(run_dir.join("state.json")).unwrap();
    unload_run(&state, &run_id, first_handle).await;

    let second_id = load_run(state.clone(), &run_dir).await.unwrap();
    assert_eq!(second_id, run_id);
    let second_handle = lookup(&state, &run_id).unwrap();
    let second = second_handle.emitter.snapshot();
    assert_eq!(
        second.pending_actions[0].status,
        crate::state::PendingActionStatus::Cancelled
    );
    assert_eq!(
        second.pending_actions[0].resolved_at,
        Some(resolved_at),
        "a second start must not resolve the same action again"
    );
    assert_eq!(second.activity_at, Some(resolved_at));
    assert_eq!(
        std::fs::read(run_dir.join("state.json")).unwrap(),
        canonical_after_first,
        "reloading the already-recovered action must not rewrite the snapshot"
    );

    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let (status, body) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{body}");
    let row = body
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["run_id"] == run_id)
        .unwrap();
    assert_eq!(row["activity_at"], resolved_at);

    unload_run(&state, &run_id, second_handle).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn reloaded_interrupted_nodes_are_stale_with_closed_attempt_spans() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("reload-interrupted"));
    let run_dir = dir.join("gate-1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let flow_path = dir.join("flow.yml");
    std::fs::write(
        &flow_path,
        r#"
name: recovered
tasks:
  - {id: a, harness: echo, workspace: task, in: root}
  - {id: b, harness: echo, workspace: task, in: middle, depends_on: [a]}
  - {id: c, harness: echo, workspace: task, in: end, depends_on: [b]}
"#,
    )
    .unwrap();
    let mut snapshot = gate_emitter([
        TaskStatus::Running,
        TaskStatus::Waiting,
        TaskStatus::Pending,
    ])
    .snapshot();
    snapshot.flow_path = flow_path;
    snapshot.out_dir = Some(run_dir.clone());
    let a = snapshot.nodes.get_mut("a").unwrap();
    a.started_at = Some(100);
    a.attempts.push(crate::state::AttemptSpan {
        started_at: 100,
        ended_at: None,
        status: None,
        verdict: None,
        queued_at: None,
        // The child was never observed to exit before the crash.
        execution_ended_at: None,
        waiting_ended_at: None,
        ..Default::default()
    });
    let b = snapshot.nodes.get_mut("b").unwrap();
    b.stderr = "earlier diagnostic".into();
    b.ask = Some("ASK: continue?".into());
    b.questions.push(crate::state::OperatorQuestion {
        id: 1,
        text: "continue?".into(),
        options: vec![],
        inline: false,
        answer: None,
        closed: false,
    });
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.clone(),
        flows_root: dir.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });

    let id = load_run(state.clone(), &run_dir).await.unwrap();
    let snap = lookup(&state, &id).unwrap().emitter.snapshot();
    for id in ["a", "b", "c"] {
        let n = &snap.nodes[id];
        assert_eq!(n.status, TaskStatus::Stale, "{id} must not reload zombie");
        assert!(n.finished_at.is_some(), "{id} has a terminal timestamp");
        assert!(
            n.attempts.iter().all(|a| a.ended_at.is_some()),
            "{id} spans closed"
        );
        assert!(
            n.stderr.contains("interrupted by zori shutdown or restart"),
            "{id} names the recovery cause: {:?}",
            n.stderr
        );
    }
    assert!(snap.nodes["b"].stderr.contains("earlier diagnostic"));
    assert!(snap.nodes["b"].ask.is_none());
    assert!(snap.nodes["b"].questions.iter().all(|q| q.closed));
    assert_eq!(snap.status, crate::state::RunStatus::Stopped);
    let mut persisted: RunState =
        serde_json::from_slice(&std::fs::read(run_dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(persisted.nodes["a"].status, TaskStatus::Stale);
    persisted.recompute_status();
    assert_eq!(persisted.status, crate::state::RunStatus::Stopped);
    let run = lookup(&state, &id).unwrap();
    run.tracked.rerun(&run.emitter, "a").await.unwrap();
    assert_eq!(
        run.emitter.snapshot().status,
        crate::state::RunStatus::Stopped
    );
    run.tracked.rerun_stale(&run.emitter).await;
    assert_eq!(
        run.emitter.snapshot().status,
        crate::state::RunStatus::Completed
    );
    wait_for_persisted_snapshot(&run.emitter).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claim_gate_steer_accepts_failed_nodes_with_resumable_sessions() {
    let em = gate_emitter([TaskStatus::Failed, TaskStatus::Failed, TaskStatus::Skipped]);
    claim_node(&em, "a", NodeAction::Steer).unwrap();
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Queued);

    let em = gate_emitter([TaskStatus::Failed, TaskStatus::Failed, TaskStatus::Skipped]);
    em.mutate(|st| st.nodes.get_mut("a").unwrap().session = None)
        .unwrap();
    let err = claim_node(&em, "a", NodeAction::Steer).unwrap_err();
    assert!(err.contains("no resumable session"), "{err}");
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Failed);
}

#[test]
fn claim_gate_refuses_while_a_descendant_is_still_owed_work() {
    // M3: the owner's scenario — the first pass is mid-flight: `a`
    // finished, `b` is running, `c` is pending. Steering or re-running
    // `a` now must be refused, naming the in-flight descendant.
    let em = gate_emitter([TaskStatus::Done, TaskStatus::Running, TaskStatus::Pending]);
    let e = claim_node(&em, "a", NodeAction::Steer).unwrap_err();
    assert!(e.contains("b") && e.contains("c"), "{e}");
    assert!(e.contains("downstream"), "{e}");
    // The refusal must leave the node exactly as it was.
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Done);
}

#[test]
fn claim_gate_blocks_transitively_not_only_children() {
    // `b` is terminal but `c` — two levels down — is still Pending:
    // the walk is transitive, so `a` is still owed.
    let em = gate_emitter([TaskStatus::Done, TaskStatus::Done, TaskStatus::Pending]);
    let e = claim_node(&em, "a", NodeAction::Rerun).unwrap_err();
    assert!(e.contains("c"), "{e}");
}

#[test]
fn claim_gate_allows_a_settled_run_and_flips_the_claim() {
    // A fully settled run (all Done): free to steer/rerun, and the claim
    // flips the node to Queued atomically.
    let em = gate_emitter([TaskStatus::Done, TaskStatus::Done, TaskStatus::Done]);
    claim_node(&em, "a", NodeAction::Rerun).unwrap();
    assert_eq!(em.snapshot().nodes["a"].status, TaskStatus::Queued);
    // The second click loses the race — status is no longer in `from`.
    let e = claim_node(&em, "a", NodeAction::Rerun).unwrap_err();
    assert!(e.contains("busy"), "{e}");
}

#[test]
fn claim_gate_terminal_descendants_are_not_owed_work() {
    // Failed/Skipped descendants are terminal: a settled-but-failed run
    // must stay re-runnable (the F03 owner's case), even deep.
    let em = gate_emitter([TaskStatus::Done, TaskStatus::Skipped, TaskStatus::Failed]);
    claim_node(&em, "a", NodeAction::Steer).unwrap();
}

#[test]
fn claim_gate_rerun_requires_done_deps_first() {
    // M4: `b` is Skipped under a Failed `a`. A rerun re-renders its
    // prompt from upstream, so the claim must be refused naming `a` —
    // BEFORE any flip, so nothing gets wiped.
    let mut tasks: Vec<crate::state::TaskMeta> = vec![
        ("a".into(), "echo".into(), None, false, vec![]),
        ("b".into(), "echo".into(), None, false, vec!["a".into()]),
        ("c".into(), "echo".into(), None, false, vec!["b".into()]),
    ];
    tasks[1].4 = vec!["a".into()];
    let st = RunState::new(
        "gate-2".into(),
        "gate".into(),
        "gate.yml".into(),
        None,
        vec![
            vec!["a".to_string()],
            vec!["b".to_string()],
            vec!["c".to_string()],
        ],
        &tasks,
    );
    let em = Emitter::new(st);
    em.mutate(|s| {
        s.nodes.get_mut("a").unwrap().status = TaskStatus::Failed;
        s.nodes.get_mut("b").unwrap().status = TaskStatus::Skipped;
    })
    .unwrap();
    let e = claim_node(&em, "b", NodeAction::Rerun).unwrap_err();
    assert!(e.contains("unfinished dependencies: a"), "{e}");
    // Refused before the flip: still Skipped, nothing claimed.
    assert_eq!(em.snapshot().nodes["b"].status, TaskStatus::Skipped);
}

#[test]
fn claim_gate_optional_failed_dep_does_not_block_rerun() {
    // An optional (`best-effort`) parent that failed never gates —
    // same rule as the scheduler's `blocked()`.
    let tasks: Vec<crate::state::TaskMeta> = vec![
        ("a".into(), "echo".into(), None, true, vec![]),
        ("b".into(), "echo".into(), None, false, vec!["a".into()]),
        ("c".into(), "echo".into(), None, false, vec!["b".into()]),
    ];
    let st = RunState::new(
        "gate-3".into(),
        "gate".into(),
        "gate.yml".into(),
        None,
        vec![
            vec!["a".to_string()],
            vec!["b".to_string()],
            vec!["c".to_string()],
        ],
        &tasks,
    );
    let em = Emitter::new(st);
    em.mutate(|s| {
        s.nodes.get_mut("a").unwrap().status = TaskStatus::Failed;
        s.nodes.get_mut("b").unwrap().status = TaskStatus::Done;
        s.nodes.get_mut("c").unwrap().status = TaskStatus::Done;
    })
    .unwrap();
    claim_node(&em, "b", NodeAction::Rerun).unwrap();
}

#[test]
fn claim_gate_steer_ignores_upstream_but_not_downstream() {
    // Steer (require_deps=false): an ancestor turned Stale by an earlier
    // steer must not lock a finished node's transcript — but the M3
    // descendant rule still applies. Here `b` (ancestor of c, pending)
    // is Stale and `c` is Done: steering `c` is fine.
    let em = gate_emitter([TaskStatus::Stale, TaskStatus::Stale, TaskStatus::Done]);
    claim_node(&em, "c", NodeAction::Steer).unwrap();
    // …while steering `b` is refused for the same reason it always was:
    // `c` is not what's owed — nothing downstream is — but `b`'s own
    // status is Stale, outside the steer's from-set.
    let e = claim_node(&em, "b", NodeAction::Steer).unwrap_err();
    assert!(e.contains("busy"), "{e}");
}

// planner-cwd: the project folder a chat is started with must reach the
// agent process as its cwd. These pin the two pure pieces `start_chat`
// delegates to; the end-to-end cwd (meta.json of both turns) is exercised
// on a live console below.

// The priority ladder for a NEW chat's folder: an explicit non-empty cwd
// from the request beats the saved default; an explicitly empty value
// asks for the classic isolated work dir; an absent field falls back to
// whatever the picker saved (None on a clean config → isolated too).
#[test]
fn chat_cwd_priority_is_explicit_then_saved_default() {
    let saved = Some("/saved/default".to_string());
    assert_eq!(
        chat_cwd(Some("/typed/now"), saved.clone()),
        Some("/typed/now".to_string()),
        "the operator's explicit choice wins"
    );
    assert_eq!(
        chat_cwd(Some("  /typed/now  "), saved.clone()),
        Some("/typed/now".to_string())
    );
    assert_eq!(
        chat_cwd(None, saved.clone()),
        saved,
        "no explicit cwd → the saved default"
    );
    assert_eq!(
        chat_cwd(None, None),
        None,
        "clean config → isolated work dir"
    );
    // An explicitly empty (or whitespace-only) cwd is a deliberate request
    // for the isolated dir, not a fallthrough to the default.
    assert_eq!(
        chat_cwd(Some(""), saved),
        None,
        "explicit empty → isolated, not the default"
    );
    assert_eq!(chat_cwd(Some("   "), None), None);
}

fn chat_req(cwd: Option<&str>) -> ChatRequest {
    ChatRequest {
        graph: None,
        attached_run: None,
        harness: "coddy".into(),
        model: "m".into(),
        prompt: "hi".into(),
        cwd: cwd.map(str::to_string),
        skills: Some(vec![]),
    }
}

#[test]
fn resolve_project_dir_names_the_path_on_every_failure() {
    assert!(resolve_project_dir("  ").unwrap_err().contains("empty"));
    let tmp = std::env::temp_dir().join(format!(
        "zori-ui-proj-{}-{}",
        std::process::id(),
        epoch_secs()
    ));
    std::fs::create_dir_all(&tmp).unwrap();
    // A reachable folder resolves to its canonical absolute self.
    let got = resolve_project_dir(tmp.to_str().unwrap()).expect("dir resolves");
    assert!(got.is_absolute(), "{}", got.display());
    assert_eq!(got, tmp.canonicalize().unwrap());
    // A missing path names both the typed value and the resolved one.
    let e = resolve_project_dir(tmp.join("nope").to_str().unwrap()).unwrap_err();
    assert!(e.contains("unavailable") && e.contains("nope"), "{e}");
    // A regular file is not a project folder.
    let f = tmp.join("file.txt");
    std::fs::write(&f, b"x").unwrap();
    let e = resolve_project_dir(f.to_str().unwrap()).unwrap_err();
    assert!(
        e.contains("not a directory") && e.contains("file.txt"),
        "{e}"
    );
    std::fs::remove_dir_all(&tmp).ok();
}

#[test]
fn chat_flow_without_a_folder_keeps_the_classic_shape() {
    let y = chat_flow_yaml(&chat_req(None), &[], "OUT", None, "").unwrap();
    let f: Flow = serde_yaml::from_str(&y).unwrap();
    assert!(f.cwd.is_none(), "no cwd without a folder: {y}");
    assert!(
        f.tasks[0].workspace.is_none(),
        "task keeps its isolated work dir: {y}"
    );
}

#[test]
fn chat_flow_with_a_folder_sets_cwd_and_workspace_flow() {
    let dir = std::env::temp_dir().join(format!(
        "zori-ui-proj2-{}-{}",
        std::process::id(),
        epoch_secs()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let y = chat_flow_yaml(
        &chat_req(Some(dir.to_str().unwrap())),
        &[],
        "OUT",
        Some(&dir),
        "",
    )
    .unwrap();
    let f: Flow = serde_yaml::from_str(&y).unwrap();
    assert_eq!(f.cwd.as_deref(), Some(dir.as_path()));
    assert_eq!(f.tasks[0].workspace, Some(crate::config::Workspace::Flow));
    // And that combination is exactly what puts the process in the folder:
    let (proc_cwd, _flag) = crate::runner::effective_cwd(&f.cwd, &f.tasks[0], None).expect("cwd");
    assert_eq!(proc_cwd, dir.canonicalize().unwrap());
    std::fs::remove_dir_all(&dir).ok();
}

// D12 as amended: a live run's graph is editable like opening sessions by
// hand. A node added mid-run launches by itself, a pending node wired to it
// waits for it (instead of being skipped), cycles and duplicates are refused,
// removing an input turns a finished consumer Stale, and the edited graph is
// persisted beside the run, never into the saved pipeline.
#[tokio::test]
async fn live_patch_adds_wires_and_removes_nodes() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("live-patch"));
    let flows = dir.join("flows");
    std::fs::create_dir_all(&flows).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: flows.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(
        r#"
name: live
default_timeout_secs: 8
watchdog: {retry: 0, nudges: 0, ask: false}
harnesses:
  probe:
    command: [sh, -c, 'while test ! -f "$2"; do sleep 0.02; done; echo result-"$2"', probe]
    model_flag: --model
    prompt_via: stdin
tasks:
  - {id: producer, harness: probe, model: gate, in: produce}
  - {id: join, harness: echo, in: summarize, depends_on: [producer]}
"#,
    );
    flow.cwd = Some(dir.clone());
    for task in &mut flow.tasks {
        task.cwd = Some(dir.clone());
        task.workspace = Some(crate::config::Workspace::Flow);
    }
    let yaml = spec_to_yaml(&flow).unwrap();
    let path = flows.join("live.yml");
    std::fs::write(&path, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(path.clone()), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    let status = |id: &str| m.emitter.snapshot().nodes.get(id).map(|n| n.status);
    let wait_for = |id: &'static str, wanted| async move {
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            while status(id) != Some(wanted) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{id} did not reach {wanted:?}"));
    };
    let patch = |v: serde_json::Value| {
        let state = state.clone();
        let run = run.clone();
        async move {
            patch_graph(
                State(state),
                AxPath(run),
                Json(serde_json::from_value(v).unwrap()),
            )
            .await
        }
    };
    wait_for("producer", TaskStatus::Running).await;

    // The original graph size does not cap independent live additions
    // when max_parallel is unset.
    let _ack = patch(json!({"add": [
        {"id": "side-a", "harness": "probe", "model": "side-a", "in": "side", "cwd": dir, "workspace": "flow"},
        {"id": "side-b", "harness": "probe", "model": "side-b", "in": "side", "cwd": dir, "workspace": "flow"}
    ]}))
    .await
    .unwrap();
    wait_for("side-a", TaskStatus::Running).await;
    wait_for("side-b", TaskStatus::Running).await;
    for id in ["side-a", "side-b"] {
        std::fs::write(dir.join(id), "").unwrap();
        wait_for(id, TaskStatus::Done).await;
    }
    let _ack = patch(json!({"remove": ["side-a", "side-b"]}))
        .await
        .unwrap();

    let _ack = patch(json!({
        "add": [{"id": "extra", "harness": "echo", "in": "extra-brief", "pos": {"x": 300.0, "y": 0.0}}],
        "wire": [["extra", "join"]],
    })).await.unwrap();
    wait_for("extra", TaskStatus::Done).await;
    assert_eq!(
        status("join"),
        Some(TaskStatus::Pending),
        "join waits for its live-wired input"
    );
    assert!(m
        .emitter
        .snapshot()
        .levels
        .concat()
        .contains(&"extra".to_string()));

    let dup = patch(json!({"add": [{"id": "extra", "harness": "echo", "in": "x"}]}))
        .await
        .unwrap_err();
    assert_eq!(dup.0, StatusCode::CONFLICT);
    let bad = patch(json!({"add": [{"id": "ghost", "harness": "no-such-cli", "in": "x"}]}))
        .await
        .unwrap_err();
    assert_eq!(bad.0, StatusCode::CONFLICT);
    let busy = patch(json!({"remove": ["producer"]})).await.unwrap_err();
    assert_eq!(
        busy.0,
        StatusCode::CONFLICT,
        "a working node cannot be removed"
    );

    std::fs::write(dir.join("gate"), "").unwrap();
    wait_for("join", TaskStatus::Done).await;
    let out = m.emitter.snapshot().nodes["join"].output.clone();
    assert!(
        out.contains("result-gate") && out.contains("extra-brief"),
        "{out}"
    );

    let cycle = patch(json!({"wire": [["join", "extra"]]}))
        .await
        .unwrap_err();
    assert_eq!(cycle.0, StatusCode::CONFLICT);
    let _ack = patch(json!({"remove": ["extra"]})).await.unwrap();
    assert_eq!(status("extra"), None);
    assert_eq!(
        status("join"),
        Some(TaskStatus::Stale),
        "a finished consumer of a removed input is stale"
    );
    assert_eq!(
        m.emitter.snapshot().nodes["join"].depends_on,
        vec!["producer".to_string()]
    );

    let snap = m.emitter.snapshot();
    assert!(
        snap.flow_path.starts_with(snap.out_dir.as_ref().unwrap()),
        "persisted beside the run"
    );
    let saved = spec(&std::fs::read_to_string(&snap.flow_path).unwrap());
    assert_eq!(
        saved
            .tasks
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        ["producer", "join"]
    );
    assert_eq!(
        spec(&std::fs::read_to_string(&path).unwrap()).tasks.len(),
        2,
        "the saved pipeline is untouched"
    );
    wait_for_persisted_snapshot(&m.emitter).await;
    std::fs::remove_dir_all(dir).unwrap();
}

// A Brief cwd edit on a live run must reach the run's own graph file, not
// just the in-memory rerun: after a graph patch the run's flow_path is
// `<run>/flow.yml` (outside flows_root), and the old persistence gate
// skipped exactly that case — the rerun really launched in the corrected
// folder while a restart silently resurrected the boot-time spec. Handoff
// from the client review (2026-11-28). Also pins the whole ladder: the
// process cwd, the persisted YAML, and the reloaded flow all agree.
#[tokio::test]
async fn rerun_fix_persists_to_the_run_owned_flow_file_across_a_restart() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("rerun-persist"));
    let flows = dir.join("flows");
    std::fs::create_dir_all(&flows).unwrap();
    let a = dir.join("a");
    let b = dir.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: flows.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let mut flow = spec(&format!(
        r#"
name: rerun-persist
default_timeout_secs: 8
watchdog: {{retry: 0, nudges: 0, ask: false}}
harnesses:
  probe:
    command: [sh, -c, 'pwd -P']
    model_flag: --model
    prompt_via: stdin
tasks:
  - {{id: work, harness: probe, model: m, in: hi, cwd: {}, workspace: flow}}
"#,
        b.display()
    ));
    let yaml = spec_to_yaml(&flow).unwrap();
    let path = flows.join("rerun-persist.yml");
    std::fs::write(&path, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(path.clone()), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    // This current-thread runtime has not polled the spawned driver yet.
    // Recovery must already be possible if the first worker beats the writer.
    let first: RunState = serde_json::from_slice(
        &std::fs::read(state.runs_root.join(&run).join("state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(first.nodes["work"].status, TaskStatus::Pending);
    let status = || m.emitter.snapshot().nodes["work"].status;
    let wait_for = |wanted: TaskStatus| async move {
        tokio::time::timeout(std::time::Duration::from_secs(6), async {
            while status() != wanted {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("work did not reach {wanted:?}"));
    };
    wait_for(TaskStatus::Done).await;
    let attempt_path = |nonce| m.tracked.art.dirs.attempt_dir("work", nonce);
    let ran_in = |nonce| {
        std::fs::read_to_string(attempt_path(nonce).join("out.txt"))
            .unwrap()
            .trim()
            .to_string()
    };
    assert_eq!(
        ran_in("r0"),
        b.canonicalize().unwrap().to_str().unwrap(),
        "first attempt runs in b"
    );

    // A graph patch moves the run's spec to the run-owned file.
    let _ack = patch_graph(
        State(state.clone()),
        AxPath(run.clone()),
        Json(serde_json::from_value(json!({"pos": {"work": {"x": 40.0, "y": 0.0}}})).unwrap()),
    )
    .await
    .unwrap();
    let snap = m.emitter.snapshot();
    assert!(
        snap.flow_path.starts_with(snap.out_dir.as_ref().unwrap()),
        "patch moved the spec beside the run"
    );

    // The Brief edit: cwd b → a, carried by the rerun request.
    flow.tasks[0].cwd = Some(a.clone());
    let fixed = serde_json::to_value(&flow.tasks[0]).unwrap();
    let rerun_state = state.clone();
    let _ack = rerun(
        State(rerun_state),
        AxPath(run.clone()),
        Json(RerunReq {
            node: "work".into(),
            task: Some(fixed),
            mode: crate::ui::control::RerunMode::Restart,
        }),
    )
    .await
    .unwrap();
    wait_for(TaskStatus::Done).await;
    assert_eq!(
        ran_in("r0-2"),
        a.canonicalize().unwrap().to_str().unwrap(),
        "the rerun really runs in a"
    );
    assert_eq!(
        attempt_path("r0-2")
            .join("meta.json")
            .to_str()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|m| m["cwd"].as_str().map(str::to_string)),
        Some(a.canonicalize().unwrap().to_str().unwrap().to_string()),
        "the rerun attempt's meta cwd is a"
    );
    // The correction reached the run-owned file, not only memory…
    let on_disk = spec(&std::fs::read_to_string(&snap.flow_path).unwrap());
    assert_eq!(
        on_disk.tasks[0].cwd.as_deref(),
        Some(a.as_path()),
        "the run-owned flow.yml carries the fix"
    );
    assert_eq!(
        spec(&std::fs::read_to_string(&path).unwrap()).tasks[0]
            .cwd
            .as_deref(),
        Some(b.as_path()),
        "the pipeline in flows/ keeps its own spec"
    );

    // …so a restart reloads the corrected folder, not the boot-time one.
    let run_dir = m.emitter.snapshot().out_dir.as_ref().unwrap().clone();
    let fresh = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: state.runs_root.clone(),
        flows_root: flows.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    // A second console pointed at this root cannot recover a live owner's run.
    let root = state.runs_root.clone();
    assert!(load_run(fresh.clone(), &run_dir).await.is_err());
    state.drivers.closed().await;
    let writer = runs_guard(&state.runs)[&run].persister.clone();
    assert!(writer.flush().await);
    // A backup beside the live run must not grant another console write
    // access to the original run by reusing the run_id in its snapshot.
    let backup = root.join("backup");
    std::fs::create_dir(&backup).unwrap();
    std::fs::copy(run_dir.join("state.json"), backup.join("state.json")).unwrap();
    assert!(load_run(fresh.clone(), &backup).await.is_err());
    drop(m);
    drop(state);
    writer.finished().await;
    let reloaded = load_run(fresh.clone(), &run_dir).await.unwrap();
    let rm = lookup(&fresh, &reloaded).unwrap();
    assert_eq!(
        rm.tracked.task("work").unwrap().cwd.as_deref(),
        Some(a.as_path()),
        "the restarted run keeps the Brief cwd fix"
    );
    let reloaded_writer = runs_guard(&fresh.runs)
        .remove(&reloaded)
        .map(|mr| mr.persister);
    drop(rm);
    drop(fresh);
    if let Some(reloaded_writer) = reloaded_writer {
        reloaded_writer.finished().await;
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn reload_cancels_pending_actions_from_interrupted_requesters_only() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("reload-actions"));
    let run_id = "restart-actions";
    let run_dir = dir.join(run_id);
    std::fs::create_dir_all(&run_dir).unwrap();
    let flow_path = run_dir.join("flow.yml");
    std::fs::write(
        &flow_path,
        r#"
name: restart-actions
orchestration: {mode: assisted}
tasks:
  - {id: executor, harness: echo, in: implement}
  - {id: finished, harness: echo, in: finished requester}
  - {id: deploy, harness: echo, in: deploy, depends_on: [executor]}
"#,
    )
    .unwrap();
    let tasks: Vec<crate::state::TaskMeta> = vec![
        ("executor".into(), "echo".into(), None, false, vec![]),
        ("finished".into(), "echo".into(), None, false, vec![]),
        (
            "deploy".into(),
            "echo".into(),
            None,
            false,
            vec!["executor".into()],
        ),
    ];
    let mut snapshot = RunState::new(
        run_id.into(),
        "restart-actions".into(),
        flow_path.clone(),
        Some(run_dir.clone()),
        vec![
            vec!["executor".into(), "finished".into()],
            vec!["deploy".into()],
        ],
        &tasks,
    );
    snapshot.orchestration = Some(crate::config::Orchestration {
        mode: crate::config::OrchestrationMode::Assisted,
        ..Default::default()
    });
    snapshot.nodes.get_mut("executor").unwrap().status = TaskStatus::Running;
    let finished = snapshot.nodes.get_mut("finished").unwrap();
    finished.status = TaskStatus::Done;
    finished.output = "already finished".into();
    let spawn_task = |id: &str| -> Box<crate::config::Task> {
        Box::new(
            serde_yaml::from_str(&format!(
                "id: {id}\nharness: echo\nin: proposed helper\ndepends_on: [executor]\n"
            ))
            .unwrap(),
        )
    };
    let now = super::control::epoch_secs();
    for (action_id, requester, task_id) in [
        ("act-stale", "executor", "helper-stale"),
        ("act-done", "finished", "helper-done"),
    ] {
        snapshot.pending_actions.push(crate::state::PendingAction {
            id: action_id.into(),
            status: crate::state::PendingActionStatus::Pending,
            requested_by: requester.into(),
            reason: Some("restart lifecycle fixture".into()),
            created_at: now,
            resolved_at: None,
            resolution: None,
            payload: crate::state::PendingActionKind::Spawn {
                task: spawn_task(task_id),
                depth: 1,
                review_round: 0,
                held_downstream: vec![],
            },
        });
    }
    let mut tasks = vec![*spawn_task("batch-root"), *spawn_task("batch-child")];
    tasks[0].depends_on.clear();
    tasks[1].depends_on = vec!["batch-root".into()];
    for task in &mut tasks {
        task.spawned_by = Some("finished".into());
    }
    snapshot.pending_actions.push(crate::state::PendingAction {
        id: "act-batch".into(),
        requested_by: "finished".into(),
        payload: crate::state::PendingActionKind::SpawnBatch {
            tasks,
            depth: 1,
            held_downstream: vec![],
        },
        ..snapshot.pending_actions[1].clone()
    });
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.clone(),
        flows_root: dir.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });

    let loaded = load_run(state.clone(), &run_dir).await.unwrap();
    let snap = lookup(&state, &loaded).unwrap().emitter.snapshot();
    assert_eq!(snap.nodes["executor"].status, TaskStatus::Stale);
    assert_eq!(snap.nodes["finished"].status, TaskStatus::Done);
    let action = |id: &str| {
        snap.pending_actions
            .iter()
            .find(|a| a.id == id)
            .unwrap()
            .clone()
    };
    let stale = action("act-stale");
    assert_eq!(stale.status, crate::state::PendingActionStatus::Cancelled);
    assert_eq!(
        stale.resolution.as_deref(),
        Some("requester interrupted by restart")
    );
    assert!(stale.resolved_at.is_some());
    let done = action("act-done");
    assert_eq!(
        done.status,
        crate::state::PendingActionStatus::Pending,
        "a proposal from an already terminal node survives for the operator"
    );
    let handle = lookup(&state, &loaded).unwrap();
    let batch = handle
        .tracked
        .approve_action(&handle.emitter, "act-batch", None, None)
        .expect("approve persisted batch");
    assert_eq!(batch.added, ["batch-root", "batch-child"]);
    let approved = handle.emitter.snapshot();
    assert_eq!(
        approved.nodes["batch-root"].spawned_by.as_deref(),
        Some("finished")
    );
    assert_eq!(approved.nodes["batch-child"].depends_on, ["batch-root"]);
    assert!(approved
        .pending_actions
        .iter()
        .find(|a| a.id == "act-done")
        .unwrap()
        .is_pending());
    drop(handle);
    let persister = runs_guard(&state.runs)
        .remove(&loaded)
        .map(|mr| mr.persister);
    drop(state);
    if let Some(persister) = persister {
        persister.finished().await;
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn reload_preserves_open_failover_decision_and_pending_consumers() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("reload-failover"));
    let run_id = "restart-failover";
    let run_dir = dir.join(run_id);
    std::fs::create_dir_all(&run_dir).unwrap();
    let flow_path = run_dir.join("flow.yml");
    std::fs::write(
        &flow_path,
        r#"
name: restart-failover
failover:
  mode: ask
  to: [claude/good]
tasks:
  - {id: a, harness: claude, model: bad, in: start}
  - {id: b, harness: echo, in: consume, depends_on: [a]}
  - {id: unrelated, harness: echo, in: other}
"#,
    )
    .unwrap();
    let tasks: Vec<crate::state::TaskMeta> = vec![
        (
            "a".into(),
            "claude".into(),
            Some("bad".into()),
            false,
            vec![],
        ),
        ("b".into(), "echo".into(), None, false, vec!["a".into()]),
        ("unrelated".into(), "echo".into(), None, false, vec![]),
    ];
    let mut snapshot = RunState::new(
        run_id.into(),
        "restart-failover".into(),
        flow_path,
        Some(run_dir.clone()),
        vec![vec!["a".into(), "unrelated".into()], vec!["b".into()]],
        &tasks,
    );
    snapshot.nodes.get_mut("a").unwrap().status = TaskStatus::Waiting;
    snapshot.pending_actions.push(crate::state::PendingAction {
        id: "act-failover".into(),
        status: crate::state::PendingActionStatus::Pending,
        requested_by: "a".into(),
        reason: Some("node failed on claude/bad".into()),
        created_at: super::control::epoch_secs(),
        resolved_at: None,
        resolution: None,
        payload: crate::state::PendingActionKind::Failover {
            node: "a".into(),
            failure: crate::watchdog::FailureInfo {
                class: crate::watchdog::FailureClass::ProviderQuota,
                summary: "usage limit reached".into(),
                retry_after: None,
                harness: "claude".into(),
                model: Some("bad".into()),
            },
            attempts: 1,
            same_pair_retry: true,
            handoffs: 0,
            max_handoffs: 2,
            candidates: vec![crate::config::FailoverTarget::new(
                "claude",
                Some("good".into()),
            )],
            ask_timeout_secs: 0,
        },
    });
    snapshot.recompute_status();
    std::fs::write(
        run_dir.join("state.json"),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.clone(),
        flows_root: dir.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });

    let loaded = load_run(state.clone(), &run_dir).await.unwrap();
    let handle = lookup(&state, &loaded).unwrap();
    let snap = handle.emitter.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Waiting);
    assert_eq!(
        snap.nodes["b"].status,
        TaskStatus::Pending,
        "a downstream consumer of an open failover decision is not crash-staled"
    );
    assert_eq!(
        snap.nodes["unrelated"].status,
        TaskStatus::Stale,
        "ordinary interrupted work keeps the existing Stale recovery"
    );
    assert!(snap.pending_actions.iter().any(|action| {
        action.id == "act-failover"
            && action.is_pending()
            && matches!(
                action.payload,
                crate::state::PendingActionKind::Failover { .. }
            )
    }));

    handle
        .tracked
        .reject_failover_action(&handle.emitter, "act-failover", Some("restart test reject"))
        .expect("persisted failover action remains rejectable");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let snap = handle.emitter.snapshot();
        if snap.nodes["b"].status == TaskStatus::Skipped {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "reloaded consumer did not observe the failover rejection: {:?}",
            snap.nodes["b"].status
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let snap = handle.emitter.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Failed);
    assert_eq!(snap.nodes["b"].status, TaskStatus::Skipped);
    unload_run(&state, &loaded, handle).await;
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn failover_actions_http_contract_approves_a_candidate_and_reports_errors() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("failover-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let script = dir.join("fake-claude.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
model=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --model) model="$2"; shift 2 ;;
    *) shift ;;
  esac
done
cat >/dev/null
if [ "$model" = bad ]; then
  echo "Usage limit reached. Your usage limit will reset in 2 hours." >&2
  exit 1
fi
printf '%s\n' '{"type":"system","subtype":"init","session_id":"sid"}'
printf '%s\n' '{"type":"result","subtype":"success","session_id":"sid","is_error":false,"result":"fallback complete"}'
"#,
    )
    .unwrap();
    let yaml = format!(
        r#"
name: failover-http
default_timeout_secs: 8
watchdog: {{retry: 0, nudges: 0, ask: false}}
failover: {{mode: ask, to: [claude/good], max_handoffs: 1}}
harnesses:
  claude:
    command: [sh, "{script}"]
    model_flag: --model
    prompt_via: stdin
tasks:
  - {{id: a, harness: claude, model: bad, in: start}}
  - {{id: b, harness: echo, in: consume, depends_on: [a]}}
"#,
        script = script.display()
    );
    let flow_path = dir.join("flow.yml");
    std::fs::write(&flow_path, &yaml).unwrap();
    let run = boot_flow(state.clone(), &yaml, Some(flow_path), vec![], None)
        .await
        .unwrap();
    let m = lookup(&state, &run).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        while m.emitter.snapshot().nodes["a"].status != TaskStatus::Waiting {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("failover decision parks the node");

    let Json(actions) = list_actions(State(state.clone()), AxPath(run.clone()))
        .await
        .unwrap();
    assert_eq!(actions.len(), 1);
    let wire = serde_json::to_value(&actions[0]).unwrap();
    assert_eq!(wire["kind"], "failover");
    assert_eq!(wire["node"], "a");
    assert_eq!(wire["failure"]["class"], "provider_quota");
    assert_eq!(wire["failure"]["harness"], "claude");
    assert_eq!(wire["failure"]["model"], "bad");
    assert_eq!(wire["candidates"], serde_json::json!(["claude/good"]));
    assert_eq!(wire["same_pair_retry"], true);
    assert_eq!(wire["handoffs"], 0);
    assert_eq!(wire["max_handoffs"], 1);

    let answer_err = answer(
        State(state.clone()),
        AxPath(run.clone()),
        Json(serde_json::from_value(json!({"node": "a", "text": "operator input"})).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(answer_err.0, StatusCode::CONFLICT);
    assert!(
        answer_err.1.contains("parked for failover"),
        "unexpected answer error: {}",
        answer_err.1
    );
    let steer_err = steer(
        State(state.clone()),
        AxPath(run.clone()),
        Json(serde_json::from_value(json!({"node": "a", "text": "operator input"})).unwrap()),
    )
    .await
    .unwrap_err();
    assert_eq!(steer_err.0, StatusCode::CONFLICT);
    assert!(
        steer_err.1.contains("failover decision"),
        "unexpected steer error: {}",
        steer_err.1
    );
    let snap = m.emitter.snapshot();
    assert_eq!(snap.nodes["a"].status, TaskStatus::Waiting);
    assert!(snap
        .pending_actions
        .iter()
        .any(|action| action.id == actions[0].id && action.is_pending()));

    let invalid = approve_action(
        State(state.clone()),
        AxPath((run.clone(), actions[0].id.clone())),
        Json(super::control::ActionDecisionReq {
            resolution: None,
            note: None,
            reason: None,
            candidate: Some(crate::config::FailoverTarget::new(
                "nosuch",
                Some("model".into()),
            )),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(invalid.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        m.emitter.snapshot().nodes["a"].status,
        TaskStatus::Waiting,
        "a bad candidate must not consume or settle the decision"
    );

    let Json(body) = approve_action(
        State(state.clone()),
        AxPath((run.clone(), actions[0].id.clone())),
        Json(super::control::ActionDecisionReq {
            resolution: None,
            note: None,
            reason: None,
            candidate: Some(crate::config::FailoverTarget::new(
                "claude",
                Some("good".into()),
            )),
        }),
    )
    .await
    .unwrap();
    assert_eq!(body["status"], "approved");
    assert_eq!(body["node"], "a");
    assert_eq!(body["action"]["status"], "approved");
    assert_eq!(body["action"]["resolution"], "candidate:claude/good");
    assert_eq!(body["state"]["nodes"]["a"]["harness"], "claude");
    assert_eq!(body["state"]["nodes"]["a"]["model"], "good");

    let conflict = approve_action(
        State(state.clone()),
        AxPath((run.clone(), actions[0].id.clone())),
        Json(super::control::ActionDecisionReq {
            resolution: None,
            note: None,
            reason: None,
            candidate: None,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(conflict.0, StatusCode::CONFLICT);

    tokio::time::timeout(std::time::Duration::from_secs(6), async {
        loop {
            let snap = m.emitter.snapshot();
            if snap.nodes["a"].status == TaskStatus::Done
                && snap.nodes["b"].status == TaskStatus::Done
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("approved failover continuation finishes the graph");
    teardown_run_fixtures(&state, vec![(run, m)], dir).await;
}

#[tokio::test]
async fn harnesses_endpoint_advertises_permission_modes() {
    let Json(list) = catalog::harnesses().await;
    let body = serde_json::to_value(&list).unwrap();
    let arr = body.as_array().unwrap();
    let find = |id: &str| arr.iter().find(|h| h["id"] == id).unwrap();

    for id in ["coddy", "codex", "opencode", "claude", "qwen", "agy"] {
        let modes = find(id)["permission_modes"].as_array().unwrap();
        assert!(
            modes.len() >= 2,
            "{id} should advertise bypass and at least one non-bypass mode: {modes:?}"
        );
        assert_eq!(modes[0]["id"], "bypass");
    }
    for id in ["pi", "echo", "prompt"] {
        assert!(
            find(id).get("permission_modes").is_none(),
            "{id} should omit permission_modes"
        );
    }
}

#[test]
fn exposure_policy_blocks_naked_and_insecure_http_exposures() {
    let lo: SocketAddr = "127.0.0.1:8787".parse().unwrap();
    let lan: SocketAddr = "0.0.0.0:8787".parse().unwrap();
    let https_pub = vec![crate::auth::PublicUrl::parse("https://zori.example.com").unwrap()];
    let http_pub = vec![crate::auth::PublicUrl::parse("http://zori.example.com").unwrap()];
    let http_lo_pub = vec![crate::auth::PublicUrl::parse("http://localhost:8787").unwrap()];

    // Loopback without public_url and without auth stays friction-free.
    assert!(validate_exposure_policy(lo, &[], false, false, false).is_ok());
    // Non-loopback or --public-url without auth is refused by default.
    assert!(validate_exposure_policy(lan, &[], false, false, false).is_err());
    assert!(validate_exposure_policy(lo, &https_pub, false, false, false).is_err());
    // Explicit --no-auth escape hatch passes without auth.
    assert!(validate_exposure_policy(lan, &[], false, true, false).is_ok());
    assert!(validate_exposure_policy(lo, &https_pub, false, true, false).is_ok());
    // Recommended setup: loopback bind + auth + https:// --public-url passes.
    assert!(validate_exposure_policy(lo, &https_pub, true, false, false).is_ok());
    assert!(validate_exposure_policy(lo, &http_lo_pub, true, false, false).is_ok());
    // Plain-HTTP authenticated exposure on non-loopback bind or http:// public URL
    // is refused unless --allow-insecure-http is explicitly passed.
    assert!(validate_exposure_policy(lan, &[], true, false, false).is_err());
    assert!(validate_exposure_policy(lo, &http_pub, true, false, false).is_err());
    assert!(validate_exposure_policy(lan, &[], true, false, true).is_ok());
    assert!(validate_exposure_policy(lo, &http_pub, true, false, true).is_ok());
}

#[test]
fn allowed_hosts_with_public_url_enforces_origin_scheme_and_ignores_wildcard_bind() {
    let pub_urls = vec![
        crate::auth::PublicUrl::parse("https://zori.example.com").unwrap(),
        crate::auth::PublicUrl::parse("https://alt.example.com:8443").unwrap(),
    ];
    let hosts = AllowedHosts::for_bind_and_public("0.0.0.0:8787".parse().unwrap(), &pub_urls);

    assert!(hosts.allows_host("zori.example.com"));
    assert!(hosts.allows_host("ZORI.EXAMPLE.COM:443"));
    assert!(hosts.allows_host("alt.example.com:8443"));
    assert!(hosts.allows_host("localhost:8787"));
    assert!(
        !hosts.allows_host("0.0.0.0:8787"),
        "wildcard bind IP must not be added to AllowedHosts"
    );
    assert!(!hosts.allows_host("evil.example"));

    assert!(hosts.allows_origin("https://zori.example.com"));
    assert!(hosts.allows_origin("https://zori.example.com:443"));
    assert!(hosts.allows_origin("https://alt.example.com:8443"));
    assert!(
        !hosts.allows_origin("http://zori.example.com"),
        "downgraded http:// origin must not match https:// public URL"
    );
    assert!(
        !hosts.allows_origin("https://alt.example.com"),
        "non-default port mismatch must be rejected"
    );
    assert!(!hosts.allows_origin("https://evil.example"));
}

#[test]
fn client_ip_respects_trust_proxy_and_ignores_spoofable_headers() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("x-forwarded-for", "1.1.1.1, 203.0.113.9".parse().unwrap());
    headers.insert("x-real-ip", "198.51.100.7".parse().unwrap());
    headers.insert("cf-connecting-ip", "192.0.2.42".parse().unwrap());
    let mut ext = axum::http::Extensions::new();
    ext.insert(axum::extract::ConnectInfo::<SocketAddr>(
        "127.0.0.1:54321".parse().unwrap(),
    ));

    // Without --trust-proxy, forwarded headers are ignored completely.
    assert_eq!(auth::client_ip(&headers, &ext, false), "127.0.0.1");
    // With --trust-proxy, ONLY the right-most X-Forwarded-For IP is used:
    // CF-Connecting-IP and X-Real-IP cannot spoof per-IP buckets behind Caddy/nginx.
    assert_eq!(auth::client_ip(&headers, &ext, true), "203.0.113.9");
    // Without X-Forwarded-For, falls back directly to TCP peer IP (still ignoring CF/X-Real-IP).
    headers.remove("x-forwarded-for");
    assert_eq!(auth::client_ip(&headers, &ext, true), "127.0.0.1");
}

fn orchestration_test_state(dir: &std::path::Path) -> Arc<AppState> {
    Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: Default::default(),
        local_endpoint: "http://127.0.0.1:0".into(),
        update: Default::default(),
    })
}

fn orchestration_claims(run_id: &str, node_id: &str, depth: u32) -> crate::control::AgentClaims {
    crate::control::AgentClaims {
        invocation_id: None,
        run_id: run_id.into(),
        node_id: node_id.into(),
        scopes: vec![
            crate::control::AgentScope::ReadRun,
            crate::control::AgentScope::ReadFleet,
            crate::control::AgentScope::Spawn,
            crate::control::AgentScope::Feedback,
        ],
        depth,
    }
}

fn post_json_sync(
    base: &str,
    path: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let mut req = test_http_agent()
        .post(&format!("{base}{path}"))
        .header("Content-Type", "application/json");
    if let Some(token) = token {
        req = req.header("Authorization", format!("Bearer {token}"));
    }
    let mut resp = req.send(body.to_string()).expect("HTTP POST response");
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().expect("response body");
    let json = serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"raw": text}));
    (status, json)
}

async fn post_json(
    base: &str,
    path: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let base = base.to_string();
    let path = path.to_string();
    let token = token.map(str::to_string);
    tokio::task::spawn_blocking(move || post_json_sync(&base, &path, token.as_deref(), body))
        .await
        .unwrap()
}

async fn get_json(base: &str, path: &str, token: Option<&str>) -> (u16, serde_json::Value) {
    let base = base.to_string();
    let path = path.to_string();
    let token = token.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        let mut req = test_http_agent().get(&format!("{base}{path}"));
        if let Some(token) = token.as_deref() {
            req = req.header("Authorization", format!("Bearer {token}"));
        }
        let mut resp = req.call().expect("HTTP GET response");
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().expect("response body");
        (
            status,
            serde_json::from_str(&text).unwrap_or_else(|_| serde_json::json!({"raw": text})),
        )
    })
    .await
    .unwrap()
}

async fn wait_node_status(m: &RunHandle, node: &str, status: TaskStatus) {
    let emitter = m.emitter.clone();
    let node = node.to_string();
    let waited = node.clone();
    tokio::time::timeout(std::time::Duration::from_secs(6), async move {
        loop {
            if emitter
                .snapshot()
                .nodes
                .get(&waited)
                .is_some_and(|n| n.status == status)
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{node} did not become {status:?}"));
}

async fn boot_orchestration_fixture(
    state: Arc<AppState>,
    dir: &std::path::Path,
    yaml: &str,
) -> String {
    // `cwd` is a throwaway non-git directory: the fixtures and the nodes they
    // spawn dynamically then use scratch workspaces instead of registering
    // `zori/*` worktrees in whatever repository the test binary runs.
    let yaml = yaml.replace("__CWD__", &dir.display().to_string());
    let path = dir.join("flow.yml");
    std::fs::write(&path, &yaml).unwrap();
    boot_flow(state, &yaml, Some(path), vec![], None)
        .await
        .unwrap()
}

#[tokio::test]
async fn agent_http_scopes_keep_operator_mutations_closed_and_manual_mode_read_only() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-orch-manual-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: manual-orch
orchestration: {mode: manual}
cwd: __CWD__
tasks:
  - {id: executor, harness: echo, in: implement}
  - {id: deploy, harness: echo, in: deploy, depends_on: [executor]}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "deploy", TaskStatus::Done).await;
    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "executor", 0))
        .unwrap();
    let token = issued.token().to_string();

    let spawn_body = serde_json::json!({
        "id": "reviewer", "harness": "echo", "task": "review",
        "after": ["self"], "reviews": "self"
    });
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        spawn_body,
    )
    .await;
    assert_eq!(status, 403, "manual mode rejects agent spawn: {body}");
    let (status, _) = post_json(
        &base,
        &format!("/api/runs/{run}/patch"),
        Some(&token),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(
        status, 403,
        "raw patch is operator-only even with Spawn scope"
    );
    let (status, _) = post_json(
        &base,
        &format!("/api/runs/{run}/actions/act-1/approve"),
        Some(&token),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, 403, "action approval is operator-only for agents");
    let (status, body) = get_json(&base, &format!("/api/runs/{run}/actions"), Some(&token)).await;
    assert_eq!(status, 200, "ReadRun may inspect the action log: {body}");
    drop(issued);
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn assisted_spawn_endpoint_enforces_allowed_huskies() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-orch-huskies-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: assisted-husky-guardrails
orchestration: {mode: assisted, allowed_huskies: [compare]}
cwd: __CWD__
tasks:
  - {id: executor, harness: echo, in: implement}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "executor", TaskStatus::Done).await;
    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "executor", 0))
        .unwrap();
    let token = issued.token().to_string();
    let spawn = |husky: Option<&str>| {
        serde_json::json!({
            "id": "reviewer",
            "husky": husky,
            "harness": "echo",
            "task": "compare the result",
            "after": ["self"],
            "reviews": "self"
        })
    };

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        serde_json::json!({"tasks":[
            {"id":"allowed","in":"inspect","husky":"compare","harness":"echo"},
            {"id":"denied","in":"inspect","husky":"derby","harness":"echo"}
        ]}),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(m.emitter.snapshot().pending_actions.is_empty());
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        spawn(None),
    )
    .await;
    assert_eq!(
        status, 403,
        "an allow-listed orchestration requires --husky: {body}"
    );
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        spawn(Some("derby")),
    )
    .await;
    assert_eq!(status, 403, "a non-listed husky is forbidden: {body}");
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        spawn(Some("compare")),
    )
    .await;
    assert_eq!(
        status, 202,
        "an allowed husky reaches the assisted approval queue: {body}"
    );
    assert_eq!(body["status"], "pending_approval");
    let action_id = body["action_id"].as_str().unwrap().to_string();

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/actions/{action_id}/reject"),
        None,
        serde_json::json!({"reason":"guardrail test complete"}),
    )
    .await;
    assert_eq!(status, 200, "operator can reject the queued spawn: {body}");
    assert!(!m.emitter.snapshot().nodes.contains_key("reviewer"));
    drop(issued);
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn autonomous_spawn_without_permission_mode_inherits_caller_ceiling() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-orch-mode-clamp"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: autonomous-permission-clamp
orchestration: {mode: autonomous, max_nodes: 3, max_depth: 1}
cwd: __CWD__
tasks:
  - {id: executor, harness: echo, in: implement, permission_mode: plan}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "executor", TaskStatus::Done).await;
    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "executor", 0))
        .unwrap();
    let token = issued.token().to_string();

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        serde_json::json!({
            "id": "helper",
            "harness": "echo",
            "task": "inspect the implementation",
            "after": ["self"]
        }),
    )
    .await;
    assert_eq!(
        status, 201,
        "non-escalating implicit mode is accepted: {body}"
    );
    assert_eq!(
        m.emitter.snapshot().nodes["helper"].permission_mode,
        Some(crate::config::PermissionMode::Plan),
        "an omitted permission mode must not fall through to the harness's bypass default"
    );
    drop(issued);
    wait_node_status(&m, "helper", TaskStatus::Done).await;
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn autonomous_spawn_endpoint_enforces_permission_depth_and_node_guardrails() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-orch-auto-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: autonomous-orch
permission_mode: plan
orchestration: {mode: autonomous, max_nodes: 4, max_depth: 1, timeout_minutes: 1}
cwd: __CWD__
tasks:
  - {id: executor, harness: echo, in: implement}
  - {id: peer, harness: echo, in: peer}
  - {id: deploy, harness: echo, in: deploy, depends_on: [executor]}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "deploy", TaskStatus::Done).await;
    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "executor", 0))
        .unwrap();
    let token = issued.token().to_string();
    let spawn = |id: &str, permission: Option<&str>| {
        serde_json::json!({
            "id": id,
            "harness": "echo",
            "task": "inspect the implementation",
            "after": ["self"],
            "reviews": if id == "reviewer" { serde_json::json!("self") } else { serde_json::Value::Null },
            "permission_mode": permission,
        })
    };

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        spawn("escalating", Some("bypass")),
    )
    .await;
    assert_eq!(
        status, 403,
        "spawn cannot escalate the caller's plan mode: {body}"
    );
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        serde_json::json!({"id":"shell","harness":"prompt","task":"not an agent","after":["self"]}),
    )
    .await;
    assert_eq!(status, 403, "non-agent harnesses are refused: {body}");

    let original_created_at = m.emitter.snapshot().created_at;
    m.emitter
        .mutate(|st| {
            st.created_at = super::control::epoch_secs().saturating_sub(120);
        })
        .unwrap();
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        serde_json::json!({"id":"late","harness":"echo","task":"too late","after":["self"],"permission_mode":"plan"}),
    )
    .await;
    assert_eq!(
        status, 409,
        "the wall-clock orchestration budget is enforced server-side: {body}"
    );
    assert!(body["error"]
        .as_str()
        .unwrap_or_default()
        .contains("timeout budget"));
    m.emitter
        .mutate(|st| st.created_at = original_created_at)
        .unwrap();

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        spawn("reviewer", Some("plan")),
    )
    .await;
    assert_eq!(status, 201, "valid autonomous spawn commits: {body}");
    assert_eq!(body["status"], "spawned");
    assert_eq!(body["depth"], 1);
    let snap = m.emitter.snapshot();
    assert!(snap.nodes.contains_key("reviewer"));
    assert!(
        !snap.nodes["deploy"]
            .depends_on
            .iter()
            .any(|d| d == "reviewer"),
        "an already-terminal downstream node is provenance, not a node to hold/rewire"
    );
    assert_eq!(snap.nodes["reviewer"].reviews.as_deref(), Some("executor"));
    assert_eq!(snap.nodes["reviewer"].depth, 1);

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        serde_json::json!({"id":"helper","harness":"echo","task":"help","after":["self"],"permission_mode":"plan"}),
    )
    .await;
    assert_eq!(
        status, 409,
        "max_nodes is enforced in the admission critical section: {body}"
    );

    let reviewer_issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "reviewer", 1))
        .unwrap();
    let reviewer_token = reviewer_issued.token().to_string();
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&reviewer_token),
        serde_json::json!({"id":"grandchild","harness":"echo","task":"too deep","after":["self"],"permission_mode":"plan"}),
    )
    .await;
    assert_eq!(status, 409, "max_depth is enforced server-side: {body}");

    drop((issued, reviewer_issued));
    wait_node_status(&m, "reviewer", TaskStatus::Done).await;
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn assisted_spawn_endpoint_holds_downstream_until_operator_approval() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-orch-assisted-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let release = dir.join("release");
    let yaml = format!(
        r#"
name: assisted-orch
orchestration: {{mode: assisted}}
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
harnesses:
  probe:
    command: [sh, -c, 'while test ! -f "$1"; do sleep 0.02; done; echo executor-done', sh, {release}]
    prompt_via: stdin
cwd: __CWD__
tasks:
  - {{id: executor, harness: probe, in: implement}}
  - {{id: deploy, harness: echo, in: deploy, depends_on: [executor]}}
"#,
        release = release.display()
    );
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(state.clone(), &dir, &yaml).await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "executor", TaskStatus::Running).await;
    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "executor", 0))
        .unwrap();
    let token = issued.token().to_string();

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/spawn"),
        Some(&token),
        serde_json::json!({
            "id": "reviewer", "harness": "echo", "task": "review implementation",
            "after": ["self"], "reviews": "self", "reason": "independent review"
        }),
    )
    .await;
    assert_eq!(
        status, 202,
        "assisted spawn is queued for the operator: {body}"
    );
    assert_eq!(body["status"], "pending_approval");
    let action_id = body["action_id"].as_str().unwrap().to_string();
    assert!(!m.emitter.snapshot().nodes.contains_key("reviewer"));

    std::fs::write(&release, "go").unwrap();
    wait_node_status(&m, "executor", TaskStatus::Done).await;
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(
        m.emitter.snapshot().nodes["deploy"].status,
        TaskStatus::Pending,
        "the pending assisted spawn holds downstream even after hard deps settle"
    );

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/actions/{action_id}/approve"),
        None,
        serde_json::json!({"note": "looks safe"}),
    )
    .await;
    assert_eq!(status, 200, "operator approval commits the spawn: {body}");
    wait_node_status(&m, "reviewer", TaskStatus::Done).await;
    // Echo cannot submit a structured verdict, so the review gate correctly
    // escalates instead of silently releasing the branch. The operator's
    // continue_downstream decision is what releases deploy.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if m.emitter.snapshot().pending_actions.iter().any(|a| {
                a.is_pending()
                    && matches!(
                        a.payload,
                        crate::state::PendingActionKind::ReviewEscalation { .. }
                    )
            }) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("review gate escalation");
    let escalation_id = m
        .emitter
        .snapshot()
        .pending_actions
        .iter()
        .find(|a| {
            a.is_pending()
                && matches!(
                    a.payload,
                    crate::state::PendingActionKind::ReviewEscalation { .. }
                )
        })
        .map(|a| a.id.clone())
        .unwrap();
    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/actions/{escalation_id}/approve"),
        None,
        serde_json::json!({"resolution":"continue_downstream"}),
    )
    .await;
    assert_eq!(
        status, 200,
        "operator can continue the branch after escalation: {body}"
    );
    wait_node_status(&m, "deploy", TaskStatus::Done).await;
    let snap = m.emitter.snapshot();
    assert!(snap.nodes["deploy"]
        .depends_on
        .iter()
        .any(|d| d == "reviewer"));
    assert_eq!(
        snap.pending_actions[0].status,
        crate::state::PendingActionStatus::Approved
    );
    let persisted = std::fs::read_to_string(dir.join("runs").join(&run).join("flow.yml"))
        .expect("dynamic flow persisted");
    assert!(persisted.contains("reviewer"), "{persisted}");
    drop(issued);
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn verdict_endpoint_uses_token_identity_enforces_idempotency_and_spawns_iteration() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-orch-verdict-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let release = dir.join("release");
    let yaml = format!(
        r#"
name: verdict-orch
orchestration: {{mode: autonomous, max_nodes: 8, max_review_rounds: 2}}
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 10
harnesses:
  probe:
    command: [sh, -c, 'while test ! -f "$1"; do sleep 0.02; done; echo review-done', sh, {release}]
    prompt_via: stdin
cwd: __CWD__
tasks:
  - {{id: executor, harness: echo, in: implement}}
  - {{id: reviewer, harness: probe, in: review, depends_on: [executor], reviews: executor}}
  - {{id: deploy, harness: echo, in: deploy, depends_on: [executor, reviewer]}}
"#,
        release = release.display()
    );
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(state.clone(), &dir, &yaml).await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "executor", TaskStatus::Done).await;
    wait_node_status(&m, "reviewer", TaskStatus::Running).await;
    let addr = spawn_test_server(state.clone()).await;
    let base = format!("http://{addr}");
    let issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "reviewer", 1))
        .unwrap();
    let token = issued.token().to_string();

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/verdict"),
        Some(&token),
        serde_json::json!({"verdict":"approved","target":"deploy","summary":"wrong target"}),
    )
    .await;
    assert_eq!(
        status, 400,
        "a formal reviewer cannot retarget its verdict: {body}"
    );

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/verdict"),
        Some(&token),
        serde_json::json!({
            "verdict":"changes_requested",
            "summary":"fix EOF handling",
            "findings":[{"severity":"high","message":"EOF leaves requests unresolved","file":"src/runner/acp.rs","line":214}]
        }),
    )
    .await;
    assert_eq!(
        status, 201,
        "changes_requested spawns the next iteration autonomously: {body}"
    );
    assert_eq!(body["status"], "iteration_spawned");
    assert_eq!(
        body["spawned_nodes"],
        serde_json::json!(["executor-v2", "reviewer-v2"])
    );
    let snap = m.emitter.snapshot();
    assert_eq!(
        snap.nodes["reviewer"]
            .review_verdict
            .as_ref()
            .unwrap()
            .reviewer,
        "reviewer"
    );
    assert_eq!(snap.nodes["reviewer"].review_round, 1);
    assert_eq!(
        snap.nodes["executor-v2"].continues.as_deref(),
        Some("executor")
    );
    assert_eq!(
        snap.nodes["reviewer-v2"].reviews.as_deref(),
        Some("executor-v2")
    );
    assert!(snap.nodes["deploy"]
        .depends_on
        .iter()
        .any(|d| d == "reviewer-v2"));

    let (status, body) = post_json(
        &base,
        &format!("/api/runs/{run}/verdict"),
        Some(&token),
        serde_json::json!({"verdict":"approved","summary":"second verdict"}),
    )
    .await;
    assert_eq!(
        status, 409,
        "a reviewer can submit exactly one verdict: {body}"
    );

    std::fs::write(&release, "go").unwrap();
    wait_node_status(&m, "reviewer", TaskStatus::Done).await;
    wait_node_status(&m, "executor-v2", TaskStatus::Done).await;
    drop(issued);
    m.tracked.stop_run();
    super::control::cancel_pending_actions(&m.emitter, "test finished");
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn persister_flush_drains_nonurgent_revision_notices() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("persister-flush"));
    std::fs::create_dir_all(&dir).unwrap();
    let ownership = super::runs::lock_run_directory(&dir).unwrap();
    let st = RunState::new(
        "persister-flush".into(),
        "flush".into(),
        "flush.yml".into(),
        Some(dir.clone()),
        vec![vec!["a".into()]],
        &[("a".into(), "echo".into(), None, false, vec![])],
    );
    let emitter = crate::state::Emitter::new(st);
    let writer = spawn_persister(emitter.clone(), dir.clone(), ownership);
    emitter
        .mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 777;
        })
        .unwrap();
    assert!(
        writer.flush().await,
        "flush acknowledges after the final write"
    );
    let disk: RunState = serde_json::from_str(
        &std::fs::read_to_string(dir.join("state.json")).expect("flushed state.json"),
    )
    .unwrap();
    assert_eq!(disk.nodes["a"].progress.bytes, 777);
    drop(emitter);
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), writer.finished())
            .await
            .is_ok(),
        "persister exits after the last emitter clone is dropped"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// Wait for every driver and the run's state.json persister to exit before
/// deleting the temporary fixture directory, eliminating `DirectoryNotEmpty`
/// cleanup races with background snapshot flushes.
async fn teardown_orchestration_fixture(
    state: &AppState,
    run_id: &str,
    m: RunHandle,
    dir: PathBuf,
) {
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(5), state.drivers.closed())
            .await
            .is_ok(),
        "orchestration test drivers did not settle before cleanup"
    );
    let persister = runs_guard(&state.runs)
        .remove(run_id)
        .map(|mr| mr.persister);
    drop(m);
    if let Some(persister) = persister {
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(5), persister.finished())
                .await
                .is_ok(),
            "run persister did not exit before directory cleanup"
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

async fn spawn_test_server(state: Arc<AppState>) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router::build_router(state);
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    addr
}

fn test_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into()
}

#[tokio::test]
async fn compact_sse_stream_recovers_monotonically_after_lag() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("compact-lag"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: compact-lag
cwd: __CWD__
tasks:
  - {id: a, harness: echo, in: hi}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "a", TaskStatus::Done).await;
    let emitter = m.emitter.clone();
    // Subscribe before the initial frame — the same dance the handler does —
    // then never poll the stream while revisions pile up: the capacity-16
    // compact channel overflows and the first recv is a lag.
    let rx = emitter.subscribe_compact();
    let initial = emitter.compact_frame();
    let initial_rev = serde_json::from_str::<serde_json::Value>(&initial).unwrap()["rev"]
        .as_u64()
        .unwrap();
    let mut published = emitter.compact_encoding_count();
    for i in 0..20u32 {
        emitter
            .mutate(|st| {
                let n = st.nodes.get_mut("a").unwrap();
                // Urgent semantic flips skip the coalescing window, and waiting for
                // the encoding counter keeps exactly one revision per frame.
                n.status = if i % 2 == 0 {
                    TaskStatus::Running
                } else {
                    TaskStatus::Done
                };
            })
            .unwrap();
        let target = published + 1;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while emitter.compact_encoding_count() < target {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("pump publishes one frame per urgent revision");
        published = target;
    }
    let latest_rev = emitter.read(|st| st.rev);
    assert!(
        latest_rev >= initial_rev + 20,
        "twenty revisions went out while the subscriber was starved"
    );

    // A nested scope drops the stream, its receiver and the extra emitter
    // clone before the fixture teardown expects the persister to exit.
    let revs = {
        use futures_util::StreamExt;
        let stream = super::runs::compact_sse_stream(
            emitter.clone(),
            rx,
            initial,
            || true,
            crate::runner::StopFlag::default(),
        );
        tokio::pin!(stream);
        let mut revs = Vec::new();
        while let Ok(Some(frame)) =
            tokio::time::timeout(std::time::Duration::from_millis(400), stream.next()).await
        {
            let frame = frame.unwrap();
            revs.push(
                serde_json::from_str::<serde_json::Value>(&frame).unwrap()["rev"]
                    .as_u64()
                    .unwrap(),
            );
            if revs.len() > 40 {
                panic!("lag recovery kept producing frames: {revs:?}");
            }
        }
        revs
    };
    drop(emitter);
    assert_eq!(revs.first(), Some(&(initial_rev)), "initial frame first");
    assert!(
        revs.windows(2).all(|pair| pair[0] <= pair[1]),
        "revisions are monotonic across the lag recovery: {revs:?}"
    );
    assert!(
        !revs
            .iter()
            .skip(1)
            .any(|rev| *rev < latest_rev && *rev > initial_rev),
        "no stale queued revision may follow the resync frame: {revs:?} (latest {latest_rev})"
    );
    assert!(
        revs.contains(&latest_rev),
        "the resync delivers the authoritative current revision: {revs:?}"
    );
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn compact_ui_state_and_lazy_node_details_keep_heavy_payloads_scoped() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("compact-ui-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(
        state.clone(),
        &dir,
        r#"
name: compact-ui-http
cwd: __CWD__
tasks:
  - {id: a, harness: echo, in: hi}
"#,
    )
    .await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "a", TaskStatus::Done).await;
    let _ = m.emitter.mutate_node_detail("a", |n| {
        n.clear_details(true);
        n.push_turn(crate::state::Role::Human, "hi");
        n.push_turn(crate::state::Role::Agent, "abc");
        n.replace_output(format!("{}output-secret", "o".repeat(20_000)));
        n.replace_stderr(format!("{}stderr-secret", "e".repeat(30_000)));
    });
    wait_for_persisted_snapshot(&m.emitter).await;
    let disk_raw = std::fs::read_to_string(
        m.emitter
            .read(|st| st.out_dir.clone().unwrap())
            .join("state.json"),
    )
    .unwrap();
    assert!(
        disk_raw.len() < 20_000,
        "state.json keeps journaled detail bounded: {} bytes",
        disk_raw.len()
    );
    assert!(!disk_raw.contains("output-secret"));
    assert!(!disk_raw.contains("stderr-secret"));
    let journal = m
        .emitter
        .read(|st| st.out_dir.clone().unwrap())
        .join("tasks/a/activity.jsonl");
    assert!(
        std::fs::metadata(&journal).unwrap().len() >= 50_000,
        "the append-only detail journal carries the large payloads"
    );

    let issued = state
        .agent_tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: run.clone(),
            node_id: "a".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();
    let bearer = format!("Bearer {}", issued.token());
    let other = state
        .agent_tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: "other-run".into(),
            node_id: "a".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();
    let other_bearer = format!("Bearer {}", other.token());
    let base = format!("http://{}", spawn_test_server(state.clone()).await);

    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = bearer.clone();
        move || {
            let agent = test_http_agent();
            let mut resp = agent
                .get(&format!("{base}/api/runs/{run}/ui-state"))
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200);
            let encoded = resp.body_mut().read_to_string().unwrap();
            assert!(!encoded.contains("output-secret"));
            assert!(!encoded.contains("stderr-secret"));
            let compact: serde_json::Value = serde_json::from_str(&encoded).unwrap();
            let node = &compact["nodes"]["a"];
            assert!(node.get("turns").is_none(), "{node}");
            assert!(node.get("output").is_none(), "{node}");
            assert!(node.get("stderr").is_none(), "{node}");
            assert_eq!(node["turns_count"], 2);
            assert_eq!(node["output_len"], 20_013);
            assert_eq!(node["stderr_len"], 30_013);
            assert!(node["detail_version"].as_str().unwrap().len() >= 8);
            node["detail_version"].as_str().unwrap().to_owned()
        }
    })
    .await
    .unwrap();

    // Use short deterministic payloads for the append-cursor assertions; the
    // compact frame above has already proven that long payloads stay out.
    let _ = m.emitter.mutate_node_detail("a", |n| {
        n.replace_output("out-");
        n.replace_stderr("err");
    });
    let (detail_version, detail_epoch) = m.emitter.read(|st| {
        (
            crate::state::compact_node_json(st, &st.nodes["a"])["detail_version"]
                .as_str()
                .unwrap()
                .to_owned(),
            st.nodes["a"].detail_epoch,
        )
    });

    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = bearer.clone();
        let detail_version = detail_version.clone();
        move || {
            let agent = test_http_agent();
            let mut resp = agent
                .get(&format!("{base}/api/runs/{run}/nodes/a/details"))
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200);
            let detail: serde_json::Value =
                serde_json::from_str(&resp.body_mut().read_to_string().unwrap()).unwrap();
            assert_eq!(detail["detail_version"], detail_version);
            assert_eq!(detail["reset"], true);
            assert_eq!(detail["turns"].as_array().unwrap().len(), 2);
            assert_eq!(detail["turns"][1]["text"], "abc");
            assert_eq!(detail["output"], "out-");
            assert_eq!(detail["stderr"], "err");
        }
    })
    .await
    .unwrap();

    // Only the final turn and the append-only output move in place. Cursors
    // turn the next detail read into a suffix rather than another full copy.
    let _ = m.emitter.mutate_node_detail("a", |n| {
        n.append_turn_text(1, "!");
        let next = format!("{}++", n.output);
        n.replace_output(next);
    });
    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = bearer.clone();
        move || {
            let agent = test_http_agent();
            let path = format!(
                "{base}/api/runs/{run}/nodes/a/details?epoch={detail_epoch}&turns=2&tail=3&output=4&stderr=3"
            );
            let mut resp = agent
                .get(&path)
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200);
            let detail: serde_json::Value =
                serde_json::from_str(&resp.body_mut().read_to_string().unwrap()).unwrap();
            assert_eq!(detail["reset"], false);
            assert_eq!(detail["turns"].as_array().unwrap().len(), 0);
            assert_eq!(detail["tail_turn"]["index"], 1);
            assert_eq!(detail["tail_turn"]["text_append"], "!");
            assert_eq!(detail["output_from"], 4);
            assert_eq!(detail["output"], "++");
            assert_eq!(detail["stderr"], "");
        }
    })
    .await
    .unwrap();

    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = bearer.clone();
        move || {
            let agent = test_http_agent();
            let mut resp = agent
                .get(&format!(
                    "{base}/api/runs/{run}/nodes/a/details?epoch={}&turns=2&tail=4&output=6&stderr=3",
                    detail_epoch + 999
                ))
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200);
            let detail: serde_json::Value =
                serde_json::from_str(&resp.body_mut().read_to_string().unwrap()).unwrap();
            assert_eq!(detail["reset"], true, "a stale epoch forces a fresh full detail");
            assert_eq!(detail["turns"].as_array().unwrap().len(), 2);
            assert_eq!(detail["output"], "out-++");
        }
    })
    .await
    .unwrap();

    // Stale cursors must degrade to a reset, never panic under the state lock:
    // a poisoned mutex would take down every later read of this run. `turns`
    // beyond the transcript end and a `tail` beyond the last turn both count.
    for impossible in [
        format!("epoch={detail_epoch}&turns=99&tail=0&output=4&stderr=3"),
        format!("epoch={detail_epoch}&turns=2&tail=9999&output=4&stderr=3"),
    ] {
        tokio::task::spawn_blocking({
            let base = base.clone();
            let run = run.clone();
            let impossible = impossible.clone();
            let bearer = bearer.clone();
            move || {
                let agent = test_http_agent();
                let mut resp = agent
                    .get(&format!(
                        "{base}/api/runs/{run}/nodes/a/details?{impossible}"
                    ))
                    .header("Authorization", &bearer)
                    .call()
                    .unwrap();
                assert_eq!(resp.status(), 200);
                let detail: serde_json::Value =
                    serde_json::from_str(&resp.body_mut().read_to_string().unwrap()).unwrap();
                assert_eq!(
                    detail["reset"], true,
                    "impossible cursors reset: {impossible}"
                );
                assert_eq!(detail["turns"].as_array().unwrap().len(), 2);
                assert_eq!(detail["output"], "out-++");
                assert_eq!(
                    detail["turn_lens"],
                    serde_json::json!([2, 4]),
                    "per-turn byte lengths ride every detail response"
                );
                assert!(
                    detail["instance"].as_u64().unwrap() != 0,
                    "detail responses carry the stream instance"
                );
            }
        })
        .await
        .unwrap();
    }
    // The run still serves consistent state after the impossible-cursor
    // requests above: the mutex was not poisoned by a panic.
    let consistent = m.emitter.snapshot().nodes["a"].output.clone();
    assert_eq!(consistent, "out-++");

    // Compact frames and detail responses share one stream instance, and a
    // re-created emitter (process restart or in-process reload) gets a fresh
    // one so browsers can invalidate their cursors.
    let frame_instance: u64 = serde_json::from_str::<serde_json::Value>(&m.emitter.compact_frame())
        .unwrap()["instance"]
        .as_u64()
        .unwrap();
    assert_ne!(frame_instance, 0);
    let detail_instance = m.emitter.stream_instance();
    assert_eq!(frame_instance, detail_instance);
    let reloaded = crate::state::Emitter::new(m.emitter.snapshot());
    assert_ne!(
        reloaded.stream_instance(),
        detail_instance,
        "a replacement emitter starts a new stream instance"
    );

    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        move || {
            let agent = test_http_agent();
            assert_eq!(
                agent
                    .get(&format!("{base}/api/runs/{run}/nodes/a/details"))
                    .header("Authorization", &other_bearer)
                    .call()
                    .unwrap()
                    .status(),
                403,
                "another run's agent token cannot read this node's detail"
            );
        }
    })
    .await
    .unwrap();

    // The CLI's legacy stream keeps its `state` event name and complete
    // RunState payload; compaction is deliberately scoped to `ui-events`.
    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = bearer.clone();
        move || {
            use std::io::BufRead;
            let agent = test_http_agent();
            let resp = agent
                .get(&format!("{base}/api/runs/{run}/events"))
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200);
            let mut reader = std::io::BufReader::new(resp.into_body().into_reader());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line.trim().is_empty() {
                    break;
                }
                lines.push(line);
            }
            assert!(lines.iter().any(|line| line.trim() == "event: state"));
            let data = lines
                .iter()
                .find_map(|line| line.strip_prefix("data:"))
                .expect("legacy SSE data line");
            let full: serde_json::Value = serde_json::from_str(data).unwrap();
            assert_eq!(full["nodes"]["a"]["turns"][1]["text"], "abc!");
            assert_eq!(full["nodes"]["a"]["output"], "out-++");
            assert!(full["nodes"]["a"].get("output_len").is_none());
        }
    })
    .await
    .unwrap();

    // Reconnect recovery: a fresh compact stream's initial frame is complete
    // enough to be the browser state by itself. It must equal the current
    // compact projection of the authoritative legacy state, not a delta or a
    // stale progress frame.
    let read_compact_initial = |agent: &ureq::Agent, base: &str, run: &str, bearer: &str| {
        use std::io::BufRead;
        let resp = agent
            .get(&format!("{base}/api/runs/{run}/ui-events"))
            .header("Authorization", bearer)
            .call()
            .unwrap();
        assert_eq!(resp.status(), 200);
        let mut reader = std::io::BufReader::new(resp.into_body().into_reader());
        let mut data = None;
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line.trim().is_empty() {
                break;
            }
            if let Some(rest) = line.strip_prefix("data:") {
                data = Some(rest.trim().to_owned());
            }
        }
        serde_json::from_str::<serde_json::Value>(&data.expect("compact SSE data line")).unwrap()
    };
    let first_compact = tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = bearer.clone();
        move || {
            let agent = test_http_agent();
            read_compact_initial(&agent, &base, &run, &bearer)
        }
    })
    .await
    .unwrap();
    m.emitter
        .mutate(|st| {
            st.nodes.get_mut("a").unwrap().progress.bytes = 42;
        })
        .unwrap();
    let reconnected_compact = tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = bearer.clone();
        move || {
            let agent = test_http_agent();
            read_compact_initial(&agent, &base, &run, &bearer)
        }
    })
    .await
    .unwrap();
    let full = m.emitter.snapshot();
    let expected_compact = crate::state::compact_state_json(&full, m.emitter.stream_instance());
    assert!(
        reconnected_compact["rev"].as_u64().unwrap() > first_compact["rev"].as_u64().unwrap(),
        "reconnect observes a newer revision"
    );
    assert_eq!(
        reconnected_compact, expected_compact,
        "the self-contained reconnect frame equals the final compact state"
    );

    // Token revocation closes already-open subscribers on both compatibility
    // surfaces: the legacy CLI stream and the compact browser stream.
    let revoked = state
        .agent_tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: run.clone(),
            node_id: "a".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();
    let revoked_bearer = format!("Bearer {}", revoked.token());
    tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = revoked_bearer.clone();
        move || {
            let agent = test_http_agent();
            let mut resp = agent
                .get(&format!("{base}/api/runs/{run}/ui-state"))
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200, "fresh agent token reads compact state");
            let _ = resp.body_mut().read_to_string().unwrap();
        }
    })
    .await
    .unwrap();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let stream_task = tokio::task::spawn_blocking({
        let base = base.clone();
        let run = run.clone();
        let bearer = revoked_bearer.clone();
        move || {
            use std::io::BufRead;
            let agent = test_http_agent();
            let mut readers = Vec::new();
            for endpoint in ["events", "ui-events"] {
                let resp = agent
                    .get(&format!("{base}/api/runs/{run}/{endpoint}"))
                    .header("Authorization", &bearer)
                    .call()
                    .unwrap_or_else(|e| panic!("{endpoint} connect failed: {e}"));
                assert_eq!(resp.status(), 200);
                let mut reader = std::io::BufReader::new(resp.into_body().into_reader());
                loop {
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line.trim().is_empty() {
                        break;
                    }
                }
                readers.push((endpoint, reader));
            }
            let _ = ready_tx.send(());
            let started = std::time::Instant::now();
            for (endpoint, mut reader) in readers {
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => assert!(
                            started.elapsed() < std::time::Duration::from_secs(4),
                            "revoked {endpoint} stream stayed open"
                        ),
                    }
                }
            }
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), ready_rx)
        .await
        .expect("both SSE streams established before revocation")
        .unwrap();
    drop(revoked);
    tokio::time::timeout(std::time::Duration::from_secs(5), stream_task)
        .await
        .expect("revoked SSE streams closed promptly")
        .unwrap();

    drop(issued);
    drop(other);
    state.drivers.closed().await;
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn router_auth_enforces_cookie_bearer_logout_security_headers_and_rate_limit() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-ui-auth-router"));
    std::fs::create_dir_all(&dir).unwrap();
    let auth_path = dir.join("auth.json");
    crate::auth::set_password(&auth_path, "correct-horse-99").unwrap();
    let (raw_token, _) = crate::auth::add_token(&auth_path, "cli").unwrap();
    let pub_urls = vec![crate::auth::PublicUrl::parse("https://zori.example.com").unwrap()];
    let runtime_auth =
        crate::auth::RuntimeAuth::load(&auth_path, &crate::auth::AuthEnv::default(), true, true)
            .unwrap();

    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind_and_public(
            "127.0.0.1:8787".parse().unwrap(),
            &pub_urls,
        ),
        auth: runtime_auth,
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let addr = spawn_test_server(state).await;
    let base = format!("http://{addr}");

    let revoked_cookie = tokio::task::spawn_blocking(move || {
        let agent = test_http_agent();

        // 1. Static UI shell and /api/auth/status remain public; protected API returns 401.
        let index = agent.get(&format!("{base}/")).call().unwrap();
        assert_eq!(index.status(), 200);
        assert_eq!(index.headers().get("x-frame-options").unwrap(), "DENY");
        assert_eq!(
            index.headers().get("x-content-type-options").unwrap(),
            "nosniff"
        );

        let mut status_resp = agent
            .get(&format!("{base}/api/auth/status"))
            .call()
            .unwrap();
        assert_eq!(status_resp.status(), 200);
        assert_eq!(
            status_resp.headers().get("cache-control").unwrap(),
            "no-store"
        );
        let status_json: serde_json::Value =
            serde_json::from_str(&status_resp.body_mut().read_to_string().unwrap()).unwrap();
        assert_eq!(status_json["enabled"], true);
        assert_eq!(status_json["authenticated"], false);
        assert_eq!(status_json["has_password"], true);

        let unauth_runs = agent.get(&format!("{base}/api/runs")).call().unwrap();
        assert_eq!(unauth_runs.status(), 401);
        assert!(unauth_runs.headers().get("www-authenticate").is_some());

        // 2. Boundary guard rejects foreign Origin on PUT and cross-site Sec-Fetch-Site.
        let bad_put = agent
            .put(&format!("{base}/api/fleet"))
            .header("Origin", "https://evil.example")
            .header("Authorization", &format!("Bearer {raw_token}"))
            .header("Content-Type", "application/json")
            .send(json!({"models": []}).to_string())
            .unwrap();
        assert_eq!(bad_put.status(), 403);

        let cross_site = agent
            .post(&format!("{base}/api/auth/logout"))
            .header("Sec-Fetch-Site", "cross-site")
            .send_empty()
            .unwrap();
        assert_eq!(cross_site.status(), 403);

        // 3. Bearer token grants access to protected APIs (also over configured public Host).
        let bearer_ok = agent
            .get(&format!("{base}/api/runs"))
            .header("Host", "zori.example.com")
            .header("Authorization", &format!("Bearer {raw_token}"))
            .call()
            .unwrap();
        assert_eq!(bearer_ok.status(), 200);

        // 4. Wrong password returns 401; correct password returns 200 + HttpOnly Secure cookie.
        let bad_login = agent
            .post(&format!("{base}/api/auth/login"))
            .header("X-Forwarded-For", "198.51.100.10")
            .header("Content-Type", "application/json")
            .send(json!({"password": "wrong-password"}).to_string())
            .unwrap();
        assert_eq!(bad_login.status(), 401);

        let good_login = agent
            .post(&format!("{base}/api/auth/login"))
            .header("Host", "zori.example.com")
            .header("Origin", "https://zori.example.com")
            .header("X-Forwarded-For", "198.51.100.10")
            .header("Content-Type", "application/json")
            .send(json!({"password": "correct-horse-99"}).to_string())
            .unwrap();
        assert_eq!(good_login.status(), 200);
        let set_cookie = good_login
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(set_cookie.contains("zori_session="), "{set_cookie}");
        assert!(set_cookie.contains("HttpOnly"), "{set_cookie}");
        assert!(set_cookie.contains("SameSite=Lax"), "{set_cookie}");
        assert!(set_cookie.contains("Secure"), "{set_cookie}");
        let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

        // 5. Cookie authenticates /api/runs and /api/auth/status.
        let authed = agent
            .get(&format!("{base}/api/runs"))
            .header("Cookie", &cookie_pair)
            .call()
            .unwrap();
        assert_eq!(authed.status(), 200);

        // 6. Logout revokes the session cookie immediately so replay fails with 401.
        let logout = agent
            .post(&format!("{base}/api/auth/logout"))
            .header("Cookie", &cookie_pair)
            .send_empty()
            .unwrap();
        assert_eq!(logout.status(), 200);
        let clear_hdr = logout
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(clear_hdr.contains("Max-Age=0"), "{clear_hdr}");

        let replayed = agent
            .get(&format!("{base}/api/runs"))
            .header("Cookie", &cookie_pair)
            .call()
            .unwrap();
        assert_eq!(replayed.status(), 401);

        // 7. Rate limiter locks out a brute-forcing IP after 5 failures.
        for _ in 0..5 {
            let r = agent
                .post(&format!("{base}/api/auth/login"))
                .header("X-Forwarded-For", "203.0.113.55")
                .header("Content-Type", "application/json")
                .send(json!({"password": "nope"}).to_string())
                .unwrap();
            assert_eq!(r.status(), 401);
        }
        let throttled = agent
            .post(&format!("{base}/api/auth/login"))
            .header("X-Forwarded-For", "203.0.113.55")
            .header("Content-Type", "application/json")
            .send(json!({"password": "correct-horse-99"}).to_string())
            .unwrap();
        assert_eq!(throttled.status(), 429);
        assert!(throttled.headers().get("retry-after").is_some());

        cookie_pair
    })
    .await
    .unwrap();

    // 8. Simulated server restart reloading the same auth store: logged-out cookie MUST stay 401.
    let reloaded_auth =
        crate::auth::RuntimeAuth::load(&auth_path, &crate::auth::AuthEnv::default(), true, true)
            .unwrap();
    let restarted_state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind_and_public(
            "127.0.0.1:8787".parse().unwrap(),
            &pub_urls,
        ),
        auth: reloaded_auth,
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let restarted_addr = spawn_test_server(restarted_state).await;
    let restarted_base = format!("http://{restarted_addr}");
    tokio::task::spawn_blocking(move || {
        let agent = test_http_agent();
        let after_restart = agent
            .get(&format!("{restarted_base}/api/runs"))
            .header("Cookie", &revoked_cookie)
            .call()
            .unwrap();
        assert_eq!(
            after_restart.status(),
            401,
            "logged-out cookie must remain revoked after server restart"
        );
    })
    .await
    .unwrap();

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn router_aborted_login_connections_still_trigger_rate_limit() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-ui-auth-abort"));
    std::fs::create_dir_all(&dir).unwrap();
    let auth_path = dir.join("auth.json");
    crate::auth::set_password(&auth_path, "correct-horse-99").unwrap();
    let runtime_auth =
        crate::auth::RuntimeAuth::load(&auth_path, &crate::auth::AuthEnv::default(), false, true)
            .unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: runtime_auth,
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let auth_state = state.clone();
    let addr = spawn_test_server(state).await;

    // Send 5 wrong-password requests sequentially and abort each TCP socket
    // before Argon2 finishes. Wait for each up-front charge before aborting:
    // this keeps the regression deterministic instead of depending on the
    // scheduler happening to poll the request future within a fixed timeout.
    // Because attempts are charged before spawning Argon2id, the 6th request
    // (even with the correct password) must be rejected with 429.
    for _ in 0..5 {
        use tokio::io::AsyncWriteExt;
        let body = r#"{"password":"wrong-password"}"#;
        let req = format!(
            "POST /api/auth/login HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Forwarded-For: 198.51.100.88\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            addr.port(),
            body.len(),
            body
        );
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(req.as_bytes()).await.unwrap();
        let before = auth_state
            .auth
            .login_failure_count_for_test("198.51.100.88");
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if auth_state
                    .auth
                    .login_failure_count_for_test("198.51.100.88")
                    > before
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("aborted login attempt was not charged before the socket closed");
        drop(stream);
        // Aborted verification continues off the async runtime; wait for its
        // Argon2 slot so the next sequential attempt is charged rather than
        // rejected as Busy by the concurrency cap.
        // Five sequential Argon2id verifications share the machine with the
        // rest of the parallel test process (and, in zori's own development
        // workflow, often other agents' builds). Two seconds is a scheduler
        // assumption, not part of the regression; keep the bound generous so
        // the test fails only when a slot is genuinely leaked.
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while auth_state.auth.available_verify_slots_for_test() < 4 {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("aborted Argon2 verification did not release its slot");
    }

    let base = format!("http://{addr}");
    tokio::task::spawn_blocking(move || {
        let agent = test_http_agent();
        let next = agent
            .post(&format!("{base}/api/auth/login"))
            .header("X-Forwarded-For", "198.51.100.88")
            .header("Content-Type", "application/json")
            .send(json!({"password": "correct-horse-99"}).to_string())
            .unwrap();
        assert_eq!(
            next.status(),
            429,
            "aborted login connections must still trigger rate limiting"
        );
    })
    .await
    .unwrap();

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn router_logout_returns_500_when_revocation_cannot_persist() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-ui-auth-logout-io"));
    std::fs::create_dir_all(&dir).unwrap();
    let auth_path = dir.join("auth.json");
    crate::auth::set_password(&auth_path, "correct-horse-99").unwrap();
    let runtime_auth =
        crate::auth::RuntimeAuth::load(&auth_path, &crate::auth::AuthEnv::default(), false, false)
            .unwrap();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: runtime_auth,
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let addr = spawn_test_server(state).await;
    let base = format!("http://{addr}");

    let cookie_pair = tokio::task::spawn_blocking({
        let base = base.clone();
        move || {
            let agent = test_http_agent();
            let login = agent
                .post(&format!("{base}/api/auth/login"))
                .header("Content-Type", "application/json")
                .send(json!({"password": "correct-horse-99"}).to_string())
                .unwrap();
            assert_eq!(login.status(), 200);
            login
                .headers()
                .get("set-cookie")
                .unwrap()
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_string()
        }
    })
    .await
    .unwrap();

    // Make the durable revocation write fail only after startup (at startup this
    // same corruption must fail closed instead of serving).
    std::fs::write(crate::auth::revoked_dir_for(&auth_path), b"not a directory").unwrap();
    tokio::task::spawn_blocking({
        let base = base.clone();
        let cookie_pair = cookie_pair.clone();
        move || {
            let agent = test_http_agent();
            let logout = agent
                .post(&format!("{base}/api/auth/logout"))
                .header("Cookie", &cookie_pair)
                .send_empty()
                .unwrap();
            assert_eq!(logout.status(), 500);
            assert!(
                logout.headers().get("set-cookie").is_none(),
                "a failed durable logout must not claim success by clearing only the browser cookie"
            );
        }
    })
    .await
    .unwrap();

    std::fs::remove_file(crate::auth::revoked_dir_for(&auth_path)).unwrap();
    tokio::task::spawn_blocking(move || {
        let agent = test_http_agent();
        let retry = agent
            .post(&format!("{base}/api/auth/logout"))
            .header("Cookie", &cookie_pair)
            .send_empty()
            .unwrap();
        assert_eq!(retry.status(), 200);
        let replayed = agent
            .get(&format!("{base}/api/runs"))
            .header("Cookie", &cookie_pair)
            .call()
            .unwrap();
        assert_eq!(replayed.status(), 401);
    })
    .await
    .unwrap();

    std::fs::remove_dir_all(dir).ok();
}

#[tokio::test]
async fn agent_token_enforces_run_scope_and_revokes_on_drop() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-agent-tok"));
    std::fs::create_dir_all(&dir).unwrap();
    let tokens = crate::control::AgentTokenStore::new();
    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: Default::default(),
        agent_tokens: tokens.clone(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    std::fs::create_dir_all(&state.runs_root).unwrap();
    std::fs::create_dir_all(&state.flows_root).unwrap();
    let run_a = boot_flow(
        state.clone(),
        "name: run-a\ntasks:\n  - {id: a, harness: echo, workspace: task, in: hi}\n",
        Some(dir.join("run-a.yml")),
        vec![],
        None,
    )
    .await
    .unwrap();
    let run_b = boot_flow(
        state.clone(),
        "name: run-b\ntasks:\n  - {id: b, harness: echo, workspace: task, in: bye}\n",
        Some(dir.join("run-b.yml")),
        vec![],
        None,
    )
    .await
    .unwrap();

    let addr = spawn_test_server(state).await;
    let base = format!("http://{addr}");

    let issued = tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: run_a.clone(),
            node_id: "a".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();
    let bearer = format!("Bearer {}", issued.token());

    tokio::task::spawn_blocking({
        let base = base.clone();
        let run_a = run_a.clone();
        let run_b = run_b.clone();
        let bearer = bearer.clone();
        move || {
            let agent = test_http_agent();
            // Permitted: own whoami, own run, own flow, fleet, skills.
            let mut who = agent
                .get(&format!("{base}/api/agent/whoami"))
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(who.status(), 200);
            let who_json: serde_json::Value =
                serde_json::from_str(&who.body_mut().read_to_string().unwrap()).unwrap();
            assert_eq!(who_json["kind"], "agent");
            assert_eq!(who_json["run_id"], run_a);
            assert_eq!(who_json["node_id"], "a");

            assert_eq!(
                agent
                    .get(&format!("{base}/api/runs/{run_a}"))
                    .header("Authorization", &bearer)
                    .call()
                    .unwrap()
                    .status(),
                200
            );
            assert_eq!(
                agent
                    .get(&format!("{base}/api/runs/{run_a}/flow"))
                    .header("Authorization", &bearer)
                    .call()
                    .unwrap()
                    .status(),
                200
            );
            assert_eq!(
                agent
                    .get(&format!("{base}/api/fleet"))
                    .header("Authorization", &bearer)
                    .call()
                    .unwrap()
                    .status(),
                200
            );

            // Forbidden: listing all runs, reading another run, mutating own run, admin endpoints.
            for path in [
                "/api/runs".to_string(),
                format!("/api/runs/{run_b}"),
                "/api/settings".to_string(),
            ] {
                assert_eq!(
                    agent
                        .get(&format!("{base}{path}"))
                        .header("Authorization", &bearer)
                        .call()
                        .unwrap()
                        .status(),
                    403,
                    "expected 403 for GET {path}"
                );
            }
            assert_eq!(
                agent
                    .post(&format!("{base}/api/runs/{run_a}/stop"))
                    .header("Authorization", &bearer)
                    .header("Content-Type", "application/json")
                    .send("{}")
                    .unwrap()
                    .status(),
                403
            );
        }
    })
    .await
    .unwrap();

    // An SSE connection admitted while the token was valid must close after
    // revocation rather than streaming fresh snapshots on the strength of the
    // original middleware check.
    let (open_tx, open_rx) = std::sync::mpsc::channel();
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    std::thread::spawn({
        let base = base.clone();
        let run_a = run_a.clone();
        let bearer = bearer.clone();
        move || {
            use std::io::BufRead;
            let agent = test_http_agent();
            let resp = agent
                .get(&format!("{base}/api/runs/{run_a}/events"))
                .header("Authorization", &bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200);
            let mut reader = std::io::BufReader::new(resp.into_body().into_reader());
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = closed_tx.send(());
                        break;
                    }
                    Ok(_) => {
                        if line.trim().is_empty() {
                            let _ = open_tx.send(());
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            open_rx
                .recv_timeout(Duration::from_secs(4))
                .expect("first SSE frame")
        }),
    )
    .await
    .expect("SSE open signal")
    .unwrap();

    // Dropping the handle revokes the token immediately (401 even with console auth off).
    drop(issued);
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            closed_rx
                .recv_timeout(Duration::from_secs(4))
                .expect("SSE close after revoke")
        }),
    )
    .await
    .expect("SSE close signal")
    .unwrap();

    tokio::task::spawn_blocking({
        let base = base.clone();
        let run_a = run_a.clone();
        move || {
            let agent = test_http_agent();
            assert_eq!(
                agent
                    .get(&format!("{base}/api/runs/{run_a}"))
                    .header("Authorization", &bearer)
                    .call()
                    .unwrap()
                    .status(),
                401
            );
        }
    })
    .await
    .unwrap();

    // The compact browser stream follows the same revocation boundary as the
    // legacy CLI stream; admission once is not a license to keep receiving.
    let issued_compact = tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: run_a.clone(),
            node_id: "a".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();
    let compact_bearer = format!("Bearer {}", issued_compact.token());
    let (open_tx, open_rx) = std::sync::mpsc::channel();
    let (closed_tx, closed_rx) = std::sync::mpsc::channel();
    std::thread::spawn({
        let base = base.clone();
        let run_a = run_a.clone();
        move || {
            use std::io::BufRead;
            let agent = test_http_agent();
            let resp = agent
                .get(&format!("{base}/api/runs/{run_a}/ui-events"))
                .header("Authorization", &compact_bearer)
                .call()
                .unwrap();
            assert_eq!(resp.status(), 200);
            let mut reader = std::io::BufReader::new(resp.into_body().into_reader());
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = closed_tx.send(());
                        break;
                    }
                    Ok(_) => {
                        if line.trim().is_empty() {
                            let _ = open_tx.send(());
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            open_rx
                .recv_timeout(Duration::from_secs(4))
                .expect("first compact SSE frame")
        }),
    )
    .await
    .expect("compact SSE open signal")
    .unwrap();
    drop(issued_compact);
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || {
            closed_rx
                .recv_timeout(Duration::from_secs(4))
                .expect("compact SSE close after revoke")
        }),
    )
    .await
    .expect("compact SSE close signal")
    .unwrap();

    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn agent_batch_wire_rejects_forbidden_and_missing_fields() {
    use super::control::SpawnReq;
    use serde_json::json;
    let task = json!({"id":"helper","in":"inspect","harness":"echo"});
    for key in [
        "spawned_by",
        "continues",
        "env",
        "args",
        "cwd",
        "workspace",
        "check",
        "watchdog",
        "pos",
        "chat",
        "timeout_secs",
        "view",
        "after",
        "independent",
        "task",
    ] {
        let mut bad = task.clone();
        bad[key] = json!(null);
        assert!(
            serde_json::from_value::<SpawnReq>(json!({"tasks":[bad]})).is_err(),
            "{key}"
        );
    }
    for payload in [
        json!({"tasks":[task],"task":"both"}),
        json!({"tasks":[task],"unknown":null}),
        json!({"tasks":[{"id":"a"}]}),
        json!({"tasks":[{"in":"a"}]}),
        json!({"task":"single","spawned_by":"forged"}),
    ] {
        assert!(
            serde_json::from_value::<SpawnReq>(payload.clone()).is_err(),
            "{payload}"
        );
    }
}

#[tokio::test]
async fn assisted_spawn_batch_http_launches_independent_helper_while_requester_runs() {
    use serde_json::json;
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("batch-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let release = dir.join("release");
    let yaml = format!(
        r#"
name: batch-http
orchestration: {{mode: assisted, max_nodes: 6, max_depth: 1}}
permission_mode: plan
watchdog: {{retry: 0, nudges: 0, ask: false}}
default_timeout_secs: 30
harnesses:
  probe:
    command: [sh, -c, 'while test ! -f "$1"; do sleep 0.02; done; echo done', sh, {}]
    prompt_via: stdin
cwd: __CWD__
tasks:
  - {{id: caller, harness: probe, in: delegate}}
"#,
        release.display()
    );
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(state.clone(), &dir, &yaml).await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "caller", TaskStatus::Running).await;
    let base = format!("http://{}", spawn_test_server(state.clone()).await);
    let path = format!("/api/runs/{run}/spawn");
    let issued = state
        .agent_tokens
        .issue(orchestration_claims(&run, "caller", 0))
        .unwrap();
    let token = Some(issued.token());
    let helper =
        json!({"id":"helper","harness":"echo","in":"inspect","optional":true,"team_context":false});
    for bad in [
        json!({"id":"x","harness":"echo","in":"bad","model":"fake"}),
        json!({"id":"x","harness":"prompt","in":"bad"}),
        json!({"id":"x","harness":"echo","in":"bad","permission_mode":"bypass"}),
        json!({"id":"x","harness":"echo","in":"bad","reviews":"self"}),
    ] {
        let (status, _) = post_json(&base, &path, token, json!({"tasks":[helper,bad]})).await;
        assert!((400..500).contains(&status));
        assert_eq!(m.tracked.tasks().len(), 1);
        assert!(m.emitter.snapshot().pending_actions.is_empty());
    }
    let batch = json!({"reason":"split","tasks":[helper,{"id":"later","harness":"echo","in":"finish","depends_on":["self","helper"]}]});
    let (status, _) = post_json(&base, &path, None, batch.clone()).await;
    assert_eq!(status, 400, "operator cannot use self");
    let (status, body) = post_json(&base, &path, token, batch).await;
    assert_eq!(status, 202, "{body}");
    assert_eq!(body["node_ids"], json!(["helper", "later"]));
    assert!(body.get("node_id").is_none());
    assert_eq!(body["action"]["kind"], "spawn-batch");
    assert_eq!(body["action"]["held_downstream"], json!([]));
    assert_eq!(body["action"]["requested_by"], "caller");
    assert_eq!(body["action"]["reason"], "split");
    assert_eq!(m.tracked.tasks().len(), 1);
    let decision = format!(
        "/api/runs/{run}/actions/{}/approve",
        body["action_id"].as_str().unwrap()
    );
    let (status, approval) = post_json(&base, &decision, None, json!({})).await;
    assert_eq!(status, 200, "{approval}");
    assert_eq!(approval["node_ids"], body["node_ids"]);
    wait_node_status(&m, "helper", TaskStatus::Done).await;
    assert_eq!(
        m.emitter.snapshot().nodes["caller"].status,
        TaskStatus::Running
    );
    let helper = m.tracked.task("helper").unwrap();
    assert!(helper.optional && helper.depends_on.is_empty());
    assert_eq!(helper.team_context, Some(false));
    assert_eq!(helper.spawned_by.as_deref(), Some("caller"));
    assert_eq!(
        m.emitter.snapshot().nodes["later"].status,
        TaskStatus::Pending
    );

    for (id, extra, deps) in [
        ("implicit", json!({}), json!(["caller"])),
        ("independent", json!({"after":[]}), json!(null)),
    ] {
        let mut req = json!({"id":id,"task":"single","harness":"echo"});
        req.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, single) = post_json(&base, &path, token, req).await;
        assert_eq!(status, 202, "{single}");
        assert_eq!(single["node_id"], id);
        assert!(single.get("node_ids").is_none());
        assert_eq!(single["action"]["task"]["depends_on"], deps);
        let reject = format!(
            "/api/runs/{run}/actions/{}/reject",
            single["action_id"].as_str().unwrap()
        );
        assert_eq!(post_json(&base, &reject, None, json!({})).await.0, 200);
    }
    std::fs::write(release, "go").unwrap();
    wait_node_status(&m, "later", TaskStatus::Done).await;
    drop(issued);
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn messages_endpoint_scoping_filtering_mark_read_and_non_invalidation() {
    use serde_json::json;
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("messages-http"));
    std::fs::create_dir_all(&dir).unwrap();
    let yaml = r#"
name: messages-http
watchdog: {retry: 0, nudges: 0, ask: false}
default_timeout_secs: 20
cwd: __CWD__
tasks:
  - {id: alpha, harness: echo, in: first task}
  - {id: beta, harness: echo, in: second task, depends_on: [alpha]}
"#;
    let state = orchestration_test_state(&dir);
    let run = boot_orchestration_fixture(state.clone(), &dir, yaml).await;
    let m = lookup(&state, &run).unwrap();
    wait_node_status(&m, "alpha", TaskStatus::Done).await;
    wait_node_status(&m, "beta", TaskStatus::Done).await;
    let beta_attempts_before = m.emitter.snapshot().nodes["beta"].attempts.len();

    let base = format!("http://{}", spawn_test_server(state.clone()).await);
    let msg_path = format!("/api/runs/{run}/messages");

    // Issue read-only scoped tokens for alpha and beta in `run`, and a token for another run.
    let alpha_tok = state
        .agent_tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: run.clone(),
            node_id: "alpha".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();
    let beta_tok = state
        .agent_tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: run.clone(),
            node_id: "beta".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();
    let other_run_tok = state
        .agent_tokens
        .issue(crate::control::AgentClaims {
            invocation_id: None,
            run_id: "other-run".into(),
            node_id: "alpha".into(),
            scopes: crate::control::AgentScope::read_only(),
            depth: 0,
        })
        .unwrap();

    // Validation errors: empty body, oversized body, unknown target.
    let (status, _) = post_json(
        &base,
        &msg_path,
        Some(alpha_tok.token()),
        json!({"to": "beta", "body": "   "}),
    )
    .await;
    assert_eq!(status, 400, "empty body must be rejected");
    let (status, _) = post_json(
        &base,
        &msg_path,
        Some(alpha_tok.token()),
        json!({"to": "beta", "body": "x".repeat(16_385)}),
    )
    .await;
    assert_eq!(status, 400, "oversized body must be rejected");
    let (status, _) = post_json(
        &base,
        &msg_path,
        Some(alpha_tok.token()),
        json!({"to": "ghost", "body": "hello"}),
    )
    .await;
    assert_eq!(status, 400, "unknown target must be rejected");

    // Cross-run token is strictly forbidden (403).
    let (status, _) = post_json(
        &base,
        &msg_path,
        Some(other_run_tok.token()),
        json!({"to": "beta", "body": "cross-run"}),
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = get_json(&base, &msg_path, Some(other_run_tok.token())).await;
    assert_eq!(status, 403);

    // Agent sends a message to beta; spoofed `from` is ignored in favor of token's `node_id`.
    let (status, sent1) = post_json(
        &base,
        &msg_path,
        Some(alpha_tok.token()),
        json!({"to": "beta", "from": "operator", "body": "check interface v2"}),
    )
    .await;
    assert_eq!(status, 200, "{sent1}");
    assert_eq!(sent1["message"]["id"], "msg-1");
    assert_eq!(sent1["message"]["from"], "alpha");
    assert_eq!(sent1["message"]["to"], "beta");
    assert_eq!(sent1["message"]["body"], "check interface v2");
    assert!(sent1["message"].get("read_at").is_none());

    // Operator sends a message to alpha (default `from` is "operator").
    let (status, sent2) = post_json(
        &base,
        &msg_path,
        None,
        json!({"to": "alpha", "body": "operator note"}),
    )
    .await;
    assert_eq!(status, 200, "{sent2}");
    assert_eq!(sent2["message"]["id"], "msg-2");
    assert_eq!(sent2["message"]["from"], "operator");
    assert_eq!(sent2["message"]["to"], "alpha");

    // Target node beta must NOT be invalidated, staled, or restarted.
    let snap = m.emitter.snapshot();
    assert_eq!(snap.nodes["beta"].status, TaskStatus::Done);
    assert_eq!(snap.nodes["beta"].attempts.len(), beta_attempts_before);
    assert_eq!(snap.messages.len(), 2);

    // Listing as beta defaults to `to=beta`.
    let (status, beta_inbox) = get_json(&base, &msg_path, Some(beta_tok.token())).await;
    assert_eq!(status, 200, "{beta_inbox}");
    assert_eq!(beta_inbox["messages"].as_array().unwrap().len(), 1);
    assert_eq!(beta_inbox["messages"][0]["id"], "msg-1");

    // Listing with `all=true` returns all messages in the run.
    let (status, all_msgs) = get_json(
        &base,
        &format!("{msg_path}?all=true"),
        Some(beta_tok.token()),
    )
    .await;
    assert_eq!(status, 200, "{all_msgs}");
    assert_eq!(all_msgs["messages"].as_array().unwrap().len(), 2);

    // `mark_read=true` as beta marks only beta's unread messages, leaving alpha's unread.
    let (status, marked) = get_json(
        &base,
        &format!("{msg_path}?unread=true&mark_read=true"),
        Some(beta_tok.token()),
    )
    .await;
    assert_eq!(status, 200, "{marked}");
    assert_eq!(marked["messages"].as_array().unwrap().len(), 1);
    assert!(marked["messages"][0]["read_at"].as_u64().is_some());

    // Subsequent unread query for beta is now empty, while alpha's message is still unread.
    let (status, beta_unread) = get_json(
        &base,
        &format!("{msg_path}?unread=true"),
        Some(beta_tok.token()),
    )
    .await;
    assert_eq!(status, 200, "{beta_unread}");
    assert!(beta_unread["messages"].as_array().unwrap().is_empty());

    let (status, alpha_unread) = get_json(
        &base,
        &format!("{msg_path}?unread=true"),
        Some(alpha_tok.token()),
    )
    .await;
    assert_eq!(status, 200, "{alpha_unread}");
    assert_eq!(alpha_unread["messages"].as_array().unwrap().len(), 1);
    assert_eq!(alpha_unread["messages"][0]["id"], "msg-2");

    // State persistence reflects messages and read_at.
    wait_for_persisted_snapshot(&m.emitter).await;
    let persisted: RunState = serde_json::from_slice(
        &std::fs::read(dir.join("runs").join(&run).join("state.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted.messages.len(), 2);
    assert!(persisted.messages[0].read_at.is_some());
    assert!(persisted.messages[1].read_at.is_none());

    // Revoked token returns 401.
    let revoked_raw = beta_tok.token().to_string();
    drop(beta_tok);
    let (status, _) = get_json(&base, &msg_path, Some(&revoked_raw)).await;
    assert_eq!(status, 401);
    let (status, _) = post_json(
        &base,
        &msg_path,
        Some(&revoked_raw),
        json!({"to": "alpha", "body": "after revoke"}),
    )
    .await;
    assert_eq!(status, 401);

    drop(alpha_tok);
    drop(other_run_tok);
    teardown_orchestration_fixture(&state, &run, m, dir).await;
}

#[tokio::test]
async fn router_serves_polaris_brand_assets_manifest_and_public_routes() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-ui-polaris"));
    std::fs::create_dir_all(&dir).unwrap();
    let auth_path = dir.join("auth.json");
    crate::auth::set_password(&auth_path, "polaris-secret-99").unwrap();
    let runtime_auth =
        crate::auth::RuntimeAuth::load(&auth_path, &crate::auth::AuthEnv::default(), false, false)
            .unwrap();

    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: dir.join("runs"),
        flows_root: dir.join("flows"),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
        auth: runtime_auth,
        agent_tokens: Default::default(),
        local_endpoint: String::new(),
        update: Default::default(),
    });
    let addr = spawn_test_server(state).await;
    let base = format!("http://{addr}");

    tokio::task::spawn_blocking(move || {
        let agent = test_http_agent();

        // Root /favicon.ico and /manifest.webmanifest allow unauthenticated GET and HEAD.
        let mut fav = agent.get(&format!("{base}/favicon.ico")).call().unwrap();
        assert_eq!(fav.status(), 200);
        assert_eq!(fav.headers().get("content-type").unwrap(), "image/x-icon");
        let fav_bytes = fav.body_mut().read_to_vec().unwrap();
        assert!(fav_bytes.starts_with(&[0, 0, 1, 0]), "valid ICO header");

        let fav_head = agent.head(&format!("{base}/favicon.ico")).call().unwrap();
        assert_eq!(fav_head.status(), 200);
        assert_eq!(
            fav_head.headers().get("content-type").unwrap(),
            "image/x-icon"
        );

        let mut manifest_resp = agent
            .get(&format!("{base}/manifest.webmanifest"))
            .call()
            .unwrap();
        assert_eq!(manifest_resp.status(), 200);
        assert!(manifest_resp
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/manifest+json"));
        let manifest_json: serde_json::Value =
            serde_json::from_str(&manifest_resp.body_mut().read_to_string().unwrap()).unwrap();
        assert_eq!(manifest_json["name"], "Zori");
        assert_eq!(manifest_json["start_url"], "/");
        assert_eq!(manifest_json["scope"], "/");

        let manifest_head = agent
            .head(&format!("{base}/manifest.webmanifest"))
            .call()
            .unwrap();
        assert_eq!(manifest_head.status(), 200);
        assert!(manifest_head
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/manifest+json"));

        // Embedded binary and vector brand assets under /web/brand/* plus /web/zymi.js.
        let expected_assets: &[(&str, &str, &[u8])] = &[
            ("/web/brand/zori-emblem.webp", "image/webp", b"RIFF"),
            ("/web/brand/planner-aurora.webp", "image/webp", b"RIFF"),
            ("/web/brand/zymi.webp", "image/webp", b"RIFF"),
            (
                "/web/brand/apple-touch-icon.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n",
            ),
            (
                "/web/brand/favicon-16.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n",
            ),
            (
                "/web/brand/favicon-32.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n",
            ),
            (
                "/web/brand/favicon-48.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n",
            ),
            ("/web/brand/icon-192.png", "image/png", b"\x89PNG\r\n\x1a\n"),
            ("/web/brand/icon-512.png", "image/png", b"\x89PNG\r\n\x1a\n"),
            (
                "/web/brand/maskable-512.png",
                "image/png",
                b"\x89PNG\r\n\x1a\n",
            ),
            ("/web/brand/favicon.ico", "image/x-icon", &[0, 0, 1, 0]),
            ("/web/brand/planner.svg", "image/svg+xml", b"<svg"),
            ("/web/brand/zori-word.woff2", "font/woff2", b"wOF2"),
        ];
        for (path, mime, magic) in expected_assets {
            let mut resp = agent.get(&format!("{base}{path}")).call().unwrap();
            assert_eq!(resp.status(), 200, "GET {path}");
            assert_eq!(
                resp.headers().get("content-type").unwrap(),
                *mime,
                "Content-Type for {path}"
            );
            let bytes = resp.body_mut().read_to_vec().unwrap();
            assert!(
                bytes.starts_with(magic),
                "{path} body does not start with expected magic bytes"
            );
            if *mime == "image/webp" {
                assert_eq!(&bytes[8..12], b"WEBP", "{path} should have WEBP signature");
            }
        }

        let mut zymi_js = agent.get(&format!("{base}/web/zymi.js")).call().unwrap();
        assert_eq!(zymi_js.status(), 200);
        assert_eq!(
            zymi_js.headers().get("content-type").unwrap(),
            "text/javascript; charset=utf-8"
        );
        assert!(zymi_js
            .body_mut()
            .read_to_string()
            .unwrap()
            .contains("export function showZymi"));

        let missing = agent
            .get(&format!("{base}/web/brand/does-not-exist.png"))
            .call()
            .unwrap();
        assert_eq!(missing.status(), 404);

        // Auth remains enforced for non-GET/HEAD on root assets, non-exact lookalikes, and APIs.
        assert_eq!(
            agent
                .post(&format!("{base}/favicon.ico"))
                .send_empty()
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            agent
                .post(&format!("{base}/manifest.webmanifest"))
                .send_empty()
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            agent
                .get(&format!("{base}/favicon.ico/extra"))
                .call()
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            agent
                .get(&format!("{base}/manifest.webmanifest.bak"))
                .call()
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            agent
                .get(&format!("{base}/api/runs"))
                .call()
                .unwrap()
                .status(),
            401
        );
    })
    .await
    .unwrap();

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn crew_http_api_security_patch_update_attempt_details_and_symlink_protection() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-ui-crew-api"));
    let runs_root = dir.join("runs");
    let flows_root = dir.join("flows");
    let work_dir = dir.join("project");
    std::fs::create_dir_all(&runs_root).unwrap();
    std::fs::create_dir_all(&flows_root).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();

    // Bind a real ephemeral port so `local_endpoint` is live for agent tokens.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let state = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: runs_root.clone(),
        flows_root: flows_root.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind(addr),
        auth: crate::auth::RuntimeAuth::disabled(),
        agent_tokens: Default::default(),
        local_endpoint: base.clone(),
        update: Default::default(),
    });
    let app = super::router::build_router(state.clone());
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // 1. Create Crew via POST /api/crews (201 Created).
    let (status, created) = post_json(
        &base,
        "/api/crews",
        None,
        json!({
            "name": "squad-alpha",
            "cwd": work_dir,
            "tasks": [
                {
                    "id": "architect",
                    "role": "System architecture",
                    "harness": "echo",
                    "read_only": true,
                    "in": ""
                },
                {
                    "id": "dev",
                    "role": "Backend Rust",
                    "harness": "echo",
                    "in": ""
                }
            ]
        }),
    )
    .await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["kind"], "crew");
    let run_id = created["run_id"].as_str().unwrap().to_string();

    // 2. GET /api/runs lists `kind: "crew"`, `crew_active`, `crew_paused`.
    let (status, runs) = get_json(&base, "/api/runs", None).await;
    assert_eq!(status, 200, "{runs}");
    let row = runs
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == run_id)
        .expect("crew in /api/runs");
    assert_eq!(row["kind"], "crew");
    assert_eq!(row["crew_active"], 0);
    assert_eq!(row["crew_paused"], false);

    // 3. GET /api/runs/:id/ui-state returns compact SSE contract (§4.3).
    let (status, ui_st) = get_json(&base, &format!("/api/runs/{run_id}/ui-state"), None).await;
    assert_eq!(status, 200, "{ui_st}");
    assert_eq!(ui_st["kind"], "crew");
    assert!(ui_st["crew"]["version"].is_u64());
    assert_eq!(ui_st["nodes"]["architect"]["role"], "System architecture");
    assert_eq!(ui_st["nodes"]["architect"]["resumable"], true);
    assert_eq!(ui_st["nodes"]["architect"]["has_session"], false);

    // 4. PATCH /api/runs/:id/patch: wire/unwire -> 400; add -> adds Pending without auto-launching!
    let (status, wire_err) = post_json(
        &base,
        &format!("/api/runs/{run_id}/patch"),
        None,
        json!({ "wire": [["architect", "dev"]] }),
    )
    .await;
    assert_eq!(status, 400, "{wire_err}");

    let (status, patched) = post_json(
        &base,
        &format!("/api/runs/{run_id}/patch"),
        None,
        json!({
            "add": [{
                "id": "qa",
                "role": "Quality assurance",
                "harness": "echo",
                "read_only": true,
                "in": ""
            }]
        }),
    )
    .await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["nodes"]["qa"]["status"], "pending");
    assert_eq!(patched["nodes"]["qa"]["role"], "Quality assurance");

    // 5. Send 2 sequential user messages to `architect` to test per-attempt details slice.
    let (status, sent1) = post_json(
        &base,
        &format!("/api/runs/{run_id}/crew/messages"),
        None,
        json!({ "to": ["architect"], "body": "first turn prompt" }),
    )
    .await;
    assert_eq!(status, 201, "{sent1}");
    let inv1_id = sent1["invocations"][0]["id"].as_str().unwrap().to_string();

    for _ in 0..100 {
        let (_, invs) =
            get_json(&base, &format!("/api/runs/{run_id}/crew/invocations"), None).await;
        if invs["invocations"][0]["status"] == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let (status, sent2) = post_json(
        &base,
        &format!("/api/runs/{run_id}/crew/messages"),
        None,
        json!({ "to": ["architect"], "body": "second turn prompt" }),
    )
    .await;
    assert_eq!(status, 201, "{sent2}");
    let inv2_id = sent2["invocations"][0]["id"].as_str().unwrap().to_string();

    for _ in 0..100 {
        let (_, invs) =
            get_json(&base, &format!("/api/runs/{run_id}/crew/invocations"), None).await;
        if invs["invocations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["status"] == "done")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Verify GET /nodes/architect/details?invocation=... returns strictly each attempt's slice!
    let (s1, d1) = get_json(
        &base,
        &format!("/api/runs/{run_id}/nodes/architect/details?invocation={inv1_id}"),
        None,
    )
    .await;
    assert_eq!(s1, 200, "{d1}");
    let nonce1 = d1["attempt"].as_str().unwrap().to_string();
    assert_eq!(d1["turns"].as_array().unwrap().len(), 1);
    assert!(d1["output"].as_str().unwrap().contains("first turn prompt"));
    assert!(d1["output_md"]
        .as_str()
        .unwrap()
        .contains("first turn prompt"));

    let (s2, d2) = get_json(
        &base,
        &format!("/api/runs/{run_id}/nodes/architect/details?invocation={inv2_id}"),
        None,
    )
    .await;
    assert_eq!(s2, 200, "{d2}");
    let nonce2 = d2["attempt"].as_str().unwrap().to_string();
    assert_ne!(nonce1, nonce2);
    assert_eq!(d2["turns"].as_array().unwrap().len(), 1);
    assert!(d2["output"]
        .as_str()
        .unwrap()
        .contains("second turn prompt"));
    assert!(!d2["output"].as_str().unwrap().contains("first turn prompt"));

    // Verify `output.md` is allowed by existing `/nodes/:node/artifact?path=...` whitelist.
    let rel_output_md = format!("tasks/architect/{nonce1}/output.md");
    let art_status = tokio::task::spawn_blocking({
        let url = format!("{base}/api/runs/{run_id}/nodes/architect/artifact?path={rel_output_md}");
        move || {
            test_http_agent()
                .get(&url)
                .call()
                .unwrap()
                .status()
                .as_u16()
        }
    })
    .await
    .unwrap();
    assert_eq!(art_status, 200);

    // 6. Edit idle `Done` member via POST /api/runs/:id/update-node -> updates role & resets session on harness change.
    let (status, updated) = post_json(
        &base,
        &format!("/api/runs/{run_id}/update-node"),
        None,
        json!({
            "node": "architect",
            "task": {
                "id": "architect",
                "role": "Lead Architect v2",
                "read_only": true,
                "harness": "prompt",
                "in": ""
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["nodes"]["architect"]["role"], "Lead Architect v2");
    assert!(
        updated["nodes"]["architect"]["session"].is_null(),
        "changing harness must clear session"
    );
    assert_eq!(updated["nodes"]["architect"]["resumable"], false);

    // 7. Security & anti-spoofing: AgentScope::Crew token matrix.
    let crew_tok = state
        .agent_tokens
        .issue(crate::control::AgentClaims {
            run_id: run_id.clone(),
            node_id: "dev".into(),
            scopes: crate::control::AgentScope::crew(),
            depth: 0,
            invocation_id: Some("inv-nonexistent".into()),
        })
        .unwrap();
    let tok = crew_tok.token().to_string();

    // Allowed read routes.
    let (st_r, _) = get_json(&base, &format!("/api/runs/{run_id}/crew/state"), Some(&tok)).await;
    assert_eq!(st_r, 200);
    let (st_m, _) = get_json(
        &base,
        &format!("/api/runs/{run_id}/crew/messages"),
        Some(&tok),
    )
    .await;
    assert_eq!(st_m, 200);
    let (st_w, _) = get_json(
        &base,
        &format!("/api/runs/{run_id}/crew/workspace"),
        Some(&tok),
    )
    .await;
    assert_eq!(st_w, 403);
    let (st_t, _) = get_json(&base, &format!("/api/runs/{run_id}/crew/trunk"), Some(&tok)).await;
    assert_eq!(st_t, 403);

    // Denied operator-only & DAG routes (403).
    for (path, body) in [
        (
            format!("/api/runs/{run_id}/crew/messages"),
            json!({"to": ["qa"], "body": "spoof"}),
        ),
        (
            format!("/api/runs/{run_id}/crew/pause"),
            json!({"paused": true}),
        ),
        (
            format!("/api/runs/{run_id}/crew/workspace"),
            json!({"workspace": "shared"}),
        ),
        (
            format!("/api/runs/{run_id}/crew/conflicts/dev/retry"),
            json!({}),
        ),
        (
            format!("/api/runs/{run_id}/crew/conflicts/dev/discard"),
            json!({}),
        ),
        (
            format!("/api/runs/{run_id}/crew/land"),
            json!({"mode": "squash"}),
        ),
        (
            format!("/api/runs/{run_id}/crew/chains/chain-1/stop"),
            json!({}),
        ),
        (
            format!("/api/runs/{run_id}/crew/invocations/{inv1_id}/stop"),
            json!({}),
        ),
        (
            format!("/api/runs/{run_id}/crew/members/qa/reset-session"),
            json!({}),
        ),
        (format!("/api/runs/{run_id}/patch"), json!({})),
        (format!("/api/runs/{run_id}/spawn"), json!({})),
        (format!("/api/runs/{run_id}/verdict"), json!({})),
        (
            "/api/crews".to_string(),
            json!({"name": "evil", "tasks": []}),
        ),
        ("/api/runs/other-run-999/crew/state".to_string(), json!({})),
    ] {
        let (code, resp) = if path.ends_with("/crew/state") {
            get_json(&base, &path, Some(&tok)).await
        } else {
            post_json(&base, &path, Some(&tok), body).await
        };
        assert_eq!(code, 403, "expected 403 for {path}, got {code}: {resp}");
    }

    // Spoofed/inactive invocation_id in /crew/say -> 403!
    let (code, resp) = post_json(
        &base,
        &format!("/api/runs/{run_id}/crew/say"),
        Some(&tok),
        json!({
            "to": ["qa"],
            "kind": "ask",
            "body": "spoofed",
            "author": "architect",
            "invocation_id": inv1_id
        }),
    )
    .await;
    assert_eq!(code, 403, "{resp}");

    // Revoked token -> 401!
    drop(crew_tok);
    let (code, _) = get_json(&base, &format!("/api/runs/{run_id}/crew/state"), Some(&tok)).await;
    assert_eq!(code, 401);

    // 8. Symlink traversal protection on /crew/artifacts/:id.
    #[cfg(unix)]
    {
        let secret = dir.join("secret.txt");
        std::fs::write(&secret, "top-secret").unwrap();
        let link_path = runs_root
            .join(&run_id)
            .join("tasks/architect")
            .join(&nonce1)
            .join("escape.txt");
        std::os::unix::fs::symlink(&secret, &link_path).unwrap();
        let m = lookup(&state, &run_id).unwrap();
        m.emitter.mutate_control(|st| {
            let crew = st.crew.as_mut().unwrap();
            crew.artifacts.insert(
                "art-symlink".into(),
                crate::crew::model::CrewArtifact {
                    id: "art-symlink".into(),
                    name: "escape.txt".into(),
                    path: format!("tasks/architect/{nonce1}/escape.txt"),
                    kind: "file".into(),
                    mime: "text/plain; charset=utf-8".into(),
                    bytes: 10,
                    sha256: "0".into(),
                    member: "architect".into(),
                    invocation_id: inv1_id.clone(),
                    attempt_nonce: nonce1.clone(),
                    description: None,
                    created_at: 1,
                },
            );
        });
        let sym_status = tokio::task::spawn_blocking({
            let url = format!("{base}/api/runs/{run_id}/crew/artifacts/art-symlink");
            move || {
                test_http_agent()
                    .get(&url)
                    .call()
                    .unwrap()
                    .status()
                    .as_u16()
            }
        })
        .await
        .unwrap();
        assert_eq!(sym_status, 400, "symlink artifact must be rejected");
    }

    // 9. Graceful shutdown + reload via load_run preserves team, sessions, messages, artifacts!
    super::router::interrupt_runs(&state);
    super::router::settle_shutdown(&state).await;

    let state2 = Arc::new(AppState {
        runs: Mutex::default(),
        drivers: Default::default(),
        shutdown: crate::runner::StopFlag::default(),
        runs_root: runs_root.clone(),
        flows_root: flows_root.clone(),
        models_cache: Mutex::default(),
        allowed_hosts: AllowedHosts::for_bind(addr),
        auth: crate::auth::RuntimeAuth::disabled(),
        agent_tokens: Default::default(),
        local_endpoint: base.clone(),
        update: Default::default(),
    });
    let reloaded_id = load_run(state2.clone(), &runs_root.join(&run_id))
        .await
        .unwrap();
    assert_eq!(reloaded_id, run_id);
    let m2 = lookup(&state2, &run_id).unwrap();
    assert!(
        m2.crew.is_some(),
        "reloaded Crew must have a live CrewCoordinator"
    );
    m2.emitter.read(|st| {
        assert_eq!(st.kind, crate::state::RunKind::Crew);
        assert_eq!(st.nodes["architect"].status, TaskStatus::Done);
        assert_eq!(
            st.nodes["architect"].role.as_deref(),
            Some("Lead Architect v2")
        );
        assert!(st.nodes.contains_key("qa"));
        let crew = st.crew.as_ref().unwrap();
        assert!(crew.messages.len() >= 4);
        assert!(crew.invocations.len() >= 2);
    });
    // Sending a new user message after restart works seamlessly!
    let (_m3, _c3, invs3) = m2
        .crew
        .as_ref()
        .unwrap()
        .send_user_message(vec!["qa".into()], "post-restart check".into(), None, false)
        .unwrap();
    for _ in 0..100 {
        let done = m2.emitter.read(|st| {
            st.crew
                .as_ref()
                .and_then(|c| c.invocation(&invs3[0].id))
                .is_some_and(|i| i.status == crate::crew::model::InvocationStatus::Done)
        });
        if done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    m2.emitter.read(|st| {
        assert_eq!(
            st.crew
                .as_ref()
                .unwrap()
                .invocation(&invs3[0].id)
                .unwrap()
                .status,
            crate::crew::model::InvocationStatus::Done
        );
    });
    super::router::interrupt_runs(&state2);
    super::router::settle_shutdown(&state2).await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn teams_pipelines_research_p0_origin_sections_modes_and_save_team() {
    let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("tpr-p0"));
    std::fs::create_dir_all(dir.join("flows")).unwrap();
    std::fs::create_dir_all(dir.join("runs")).unwrap();
    let state = orchestration_test_state(&dir);

    // 1. Pipeline booted from a file inside flows_root records a Template
    //    origin (path relativized to the flows root) in the pipeline section.
    let flow_yaml = "name: pipe\ntasks:\n  - {id: a, harness: echo, in: hi}\n";
    let flow_path = dir.join("flows").join("pipe.yml");
    std::fs::write(&flow_path, flow_yaml).unwrap();
    let pipe_run = boot_flow(state.clone(), flow_yaml, Some(flow_path), vec![], None)
        .await
        .unwrap();
    let pipe_handle = lookup(&state, &pipe_run).unwrap();
    {
        let snap = pipe_handle.emitter.snapshot();
        assert_eq!(
            snap.origin,
            Some(crate::state::RunOrigin::Template {
                path: "pipe.yml".into()
            })
        );
        assert_eq!(snap.section(), crate::state::RunSection::Pipeline);
    }
    wait_node_status(&pipe_handle, "a", TaskStatus::Done).await;

    // 2. Canvas-created crew: team section, no origin.
    let (status, created) = super::crew::create_crew(
        State(state.clone()),
        axum::http::Extensions::new(),
        Json(json!({
            "name": "squad",
            "cwd": dir,
            "tasks": [{ "id": "dev", "harness": "echo", "in": "" }]
        })),
    )
    .await
    .unwrap_or_else(|e| panic!("create_crew failed: {}", e.into_response().status()));
    assert_eq!(status, StatusCode::CREATED, "{}", created.0);
    let crew_run = created.0["run_id"].as_str().unwrap().to_string();
    let crew_handle = lookup(&state, &crew_run).unwrap();
    {
        let snap = crew_handle.emitter.snapshot();
        assert_eq!(snap.section(), crate::state::RunSection::Team);
        assert_eq!(snap.origin, None);
    }

    // 3. Save team: writes a mode:crew template, 409s without overwrite,
    //    honours overwrite, and the file round-trips through validation and
    //    a real crew boot (the "open template -> New Crew" path).
    let save = |name: Option<&str>, overwrite: bool| {
        let req = serde_json::from_value::<super::crew::SaveTeamReq>(json!({
            "name": name,
            "overwrite": overwrite
        }))
        .unwrap();
        super::crew::crew_save_team(
            State(state.clone()),
            AxPath(crew_run.clone()),
            axum::http::Extensions::new(),
            Json(req),
        )
    };
    let saved = save(None, false)
        .await
        .unwrap_or_else(|e| panic!("crew_save_team failed: {}", e.into_response().status()));
    let saved_path = dir.join("flows").join("squad.yml");
    assert_eq!(
        saved.0["path"].as_str().unwrap(),
        saved_path.to_string_lossy()
    );
    let saved_yaml = std::fs::read_to_string(&saved_path).unwrap();
    assert!(saved_yaml.contains("mode: crew"), "{saved_yaml}");
    let saved_flow: Flow = serde_yaml::from_str(&saved_yaml).unwrap();
    assert_eq!(saved_flow.mode, crate::config::FlowMode::Crew);
    validate_flow_spec(&saved_flow).expect("saved team must validate");

    let conflict = save(Some("squad"), false)
        .await
        .expect_err("second save must conflict");
    assert_eq!(
        axum::response::IntoResponse::into_response(conflict).status(),
        StatusCode::CONFLICT
    );
    let _ = save(Some("squad"), true)
        .await
        .unwrap_or_else(|e| panic!("overwrite save failed: {}", e.into_response().status()));

    // Boot the saved template as a crew run — provenance becomes Template.
    let template_run = boot_flow(
        state.clone(),
        &saved_yaml,
        Some(saved_path.clone()),
        vec![],
        None,
    )
    .await
    .unwrap();
    let template_handle = lookup(&state, &template_run).unwrap();
    {
        let snap = template_handle.emitter.snapshot();
        assert!(snap.kind.is_crew());
        assert_eq!(
            snap.origin,
            Some(crate::state::RunOrigin::Template {
                path: "squad.yml".into()
            })
        );
        assert_eq!(snap.section(), crate::state::RunSection::Team);
    }

    // 4. /api/flows reports mode; /api/runs reports origin + section.
    std::fs::write(
        dir.join("flows").join("exp.yml"),
        "name: exp\nmode: experiment\ntasks: []\n",
    )
    .unwrap();
    std::fs::write(dir.join("flows").join("bad.yml"), "foo: [unclosed\n").unwrap();
    let flows = list_flows(State(state.clone())).await.unwrap().0;
    let mode_of = |file: &str| {
        flows
            .iter()
            .find(|f| f["name"] == file)
            .unwrap_or_else(|| panic!("{file} missing from /api/flows"))["mode"]
            .clone()
    };
    assert_eq!(mode_of("pipe.yml"), json!("pipeline"));
    assert_eq!(mode_of("squad.yml"), json!("crew"));
    assert_eq!(mode_of("exp.yml"), json!("experiment"));
    assert_eq!(mode_of("bad.yml"), serde_json::Value::Null);

    let runs_json = serde_json::to_value(list_runs(State(state.clone())).await.0).unwrap();
    let runs = runs_json.as_array().unwrap();
    let row_of = |run_id: &str| {
        runs.iter()
            .find(|r| r["run_id"] == run_id)
            .unwrap_or_else(|| panic!("{run_id} missing from /api/runs"))
            .clone()
    };
    let pipe_row = row_of(&pipe_run);
    assert_eq!(pipe_row["section"], json!("pipeline"));
    assert_eq!(pipe_row["origin"]["kind"], json!("template"));
    assert_eq!(pipe_row["origin"]["path"], json!("pipe.yml"));
    assert_eq!(row_of(&crew_run)["section"], json!("team"));
    assert!(row_of(&crew_run).get("origin").is_none());
    let template_row = row_of(&template_run);
    assert_eq!(template_row["section"], json!("team"));
    assert_eq!(template_row["origin"]["path"], json!("squad.yml"));

    let _ = (pipe_handle, crew_handle, template_handle);
    super::router::interrupt_runs(&state);
    super::router::settle_shutdown(&state).await;
    let _ = std::fs::remove_dir_all(&dir);
}
