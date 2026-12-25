use super::*;

/// The on-disk cache envelope. The report itself is never authoritative: a
/// cached value is served only when the block-bearing transcript turn and the
/// digest of every source output still match the live snapshot.
#[derive(Debug, Serialize, Deserialize)]
struct CompareCache {
    turn: Option<usize>,
    sources_sha256: String,
    report: crate::compare::Report,
}

fn latest_block_turn(node: &crate::state::TaskNode) -> Option<usize> {
    node.turns
        .iter()
        .enumerate()
        .rev()
        .find(|(_, turn)| {
            turn.role == crate::state::Role::Agent && crate::compare::extract(&turn.text).is_some()
        })
        .map(|(index, _)| index)
}

fn sources_digest(ids: &[String], snap: &RunState) -> String {
    let mut keyed = String::new();
    for id in ids {
        let output = snap.nodes.get(id).map(|n| n.output.as_str()).unwrap_or("");
        keyed.push_str(id);
        keyed.push('\0');
        keyed.push_str(&crate::artifacts::sha256_hex(output.as_bytes()));
        keyed.push('\n');
    }
    crate::artifacts::sha256_hex(keyed.as_bytes())
}

/// `GET /api/runs/:id/compare/:node` — recompute the resolved compare report
/// from the transcript and the sources' current outputs, cached in the node's
/// artifact directory keyed by (block turn, source-output digest).
pub(super) async fn get_compare(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, node)): AxPath<(String, String)>,
) -> Result<Json<crate::compare::Report>, ApiError> {
    let m = lookup(&state, &id)?;
    let mut scan_ids = m
        .tracked
        .task(&node)
        .map(|task| task.depends_on.clone())
        .unwrap_or_default();
    scan_ids.push(node.clone());
    scan_ids.sort();
    scan_ids.dedup();
    let snap = m
        .emitter
        .try_snapshot_hydrating(scan_ids.iter().map(String::as_str))
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let Some(task_node) = snap.nodes.get(&node) else {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")));
    };
    let task = m.tracked.task(&node);
    if task.as_ref().and_then(|t| t.view.as_deref()) != Some("compare") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("node '{node}' is not a compare node (no view: compare)"),
        ));
    }
    let task = task.expect("checked above");

    let turn = latest_block_turn(task_node);
    let ids = crate::compare::source_ids(&task.depends_on, &snap);
    let digest = sources_digest(&ids, &snap);
    let dir = m.tracked.art.dirs.task_dir(&node);
    let path = dir.join("compare.json");

    if let Ok(text) = tokio::fs::read_to_string(&path).await {
        if let Ok(cache) = serde_json::from_str::<CompareCache>(&text) {
            if cache.turn == turn && cache.sources_sha256 == digest {
                return Ok(Json(cache.report));
            }
        }
    }

    let now = epoch_secs();
    let Some(report) = crate::compare::build_report(&id, &node, &task, &snap, now) else {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")));
    };
    let cache = CompareCache {
        turn,
        sources_sha256: digest,
        report: report.clone(),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&cache) {
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            eprintln!("warning: creating compare cache dir {}: {e}", dir.display());
        } else {
            let tmp = dir.join("compare.json.tmp");
            match tokio::fs::write(&tmp, bytes).await {
                Ok(()) => {
                    if let Err(e) = tokio::fs::rename(&tmp, &path).await {
                        eprintln!("warning: replacing {}: {e}", path.display());
                    }
                }
                Err(e) => eprintln!("warning: writing compare cache {}: {e}", path.display()),
            }
        }
    }
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Flow, Task};
    use std::collections::BTreeMap;

    fn task(id: &str, harness: &str, deps: &[&str], view: Option<&str>) -> Task {
        Task {
            role: None,
            read_only: false,
            skills: vec![],
            watchdog: None,
            id: id.into(),
            harness: harness.into(),
            husky: None,
            view: view.map(str::to_string),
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
            workspace: Some(crate::config::Workspace::Task),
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

    async fn fixture(view: Option<&str>) -> (std::sync::Arc<AppState>, String, PathBuf) {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("compare-api"));
        let flow = Flow {
            mode: crate::config::FlowMode::Pipeline,
            crew: None,
            orchestration: None,
            skills: vec![],
            skills_dirs: vec![],
            team_context: None,
            watchdog: None,
            name: "compare-api".into(),
            harnesses: BTreeMap::new(),
            inputs: BTreeMap::new(),
            cwd: None,
            permission_mode: None,
            default_timeout_secs: None,
            max_parallel: None,
            tasks: vec![
                task("a", "echo", &[], None),
                task("b", "echo", &[], None),
                task("compare", "echo", &["a", "b"], view),
            ],
            failover: None,
        };
        let yaml = crate::ui::spec_to_yaml(&flow).unwrap();
        let flows = dir.join("flows");
        std::fs::create_dir_all(&flows).unwrap();
        let path = flows.join("flow.yml");
        std::fs::write(&path, &yaml).unwrap();
        let state = std::sync::Arc::new(AppState {
            runs: Mutex::new(HashMap::new()),
            drivers: Default::default(),
            shutdown: crate::runner::StopFlag::default(),
            runs_root: dir.join("runs"),
            flows_root: flows,
            models_cache: Mutex::new(HashMap::new()),
            allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
            auth: Default::default(),
            agent_tokens: Default::default(),
            local_endpoint: String::new(),
            update: Default::default(),
        });
        let run = boot_flow(state.clone(), &yaml, Some(path), vec![], None)
            .await
            .unwrap();
        (state, run, dir)
    }

    #[tokio::test]
    async fn compare_endpoint_rejects_a_non_compare_node() {
        let (state, run, dir) = fixture(None).await;
        let err = get_compare(State(state), AxPath((run.clone(), "compare".into())))
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("not a compare node"), "{}", err.1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn compare_endpoint_reports_missing_before_a_block_and_fills_sources() {
        let (state, run, dir) = fixture(Some("compare")).await;
        // The echo compare node runs immediately and echoes its prompt rather
        // than emitting a block; missing is the honest report state. Sources
        // are still present so the window can render their reports.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let snap = lookup(&state, &run).unwrap().emitter.snapshot();
                if snap.nodes["compare"].status == TaskStatus::Done {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let Json(report) = get_compare(
            State(state.clone()),
            AxPath((run.clone(), "compare".into())),
        )
        .await
        .unwrap();
        assert_eq!(report.state, crate::compare::CompareState::Missing);
        assert_eq!(report.turn, None);
        assert_eq!(report.sources.len(), 2);
        assert_eq!(report.sources[0].id, "a");
        assert!(report.ideas.is_empty());
        let snap = lookup(&state, &run).unwrap().emitter.snapshot();
        let mark = snap.nodes["compare"].compare.as_ref().unwrap();
        assert_eq!(mark.fix_rounds, crate::compare::MAX_COMPARE_FIXES);
        assert_eq!(mark.state, "missing");
        std::fs::remove_dir_all(dir).unwrap();
    }
    fn valid_compare_flow(dir: &std::path::Path) -> Flow {
        std::fs::create_dir_all(dir).unwrap();
        let script = dir.join("comparecli.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
cat <<'REPLY'
analysis prose

```zori-compare
{"version":1,"sources":["a","b"],"ideas":[{"id":"i1","kind":"shared","title":"Shared fact","summary":"both say it","quotes":{"a":"say a","b":"say b"}}]}
```
REPLY
"#,
        )
        .unwrap();
        let mut harnesses = BTreeMap::new();
        harnesses.insert(
            "comparecli".to_string(),
            crate::config::HarnessOverride {
                transcript_chat: Some(true),
                command: Some(vec!["sh".into(), script.display().to_string()]),
                prompt_via: Some(crate::config::PromptVia::File),
                prompt_file_flag: Some("--prompt-file".into()),
                ..Default::default()
            },
        );
        let mut compare = task("compare", "comparecli", &["a", "b"], Some("compare"));
        compare.in_field = "compare these".into();
        Flow {
            mode: crate::config::FlowMode::Pipeline,
            crew: None,
            orchestration: None,
            skills: vec![],
            skills_dirs: vec![],
            team_context: None,
            watchdog: None,
            name: "compare-api-ok".into(),
            harnesses,
            inputs: BTreeMap::new(),
            cwd: None,
            permission_mode: None,
            default_timeout_secs: Some(10),
            max_parallel: Some(1),
            tasks: vec![
                task("a", "echo", &[], None),
                task("b", "echo", &[], None),
                compare,
            ],
            failover: None,
        }
    }

    async fn boot_fixture(flow: Flow, prefix: &str) -> (std::sync::Arc<AppState>, String, PathBuf) {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id(prefix));
        let yaml = crate::ui::spec_to_yaml(&flow).unwrap();
        let flows = dir.join("flows");
        std::fs::create_dir_all(&flows).unwrap();
        let path = flows.join("flow.yml");
        std::fs::write(&path, &yaml).unwrap();
        let state = std::sync::Arc::new(AppState {
            runs: Mutex::new(HashMap::new()),
            drivers: Default::default(),
            shutdown: crate::runner::StopFlag::default(),
            runs_root: dir.join("runs"),
            flows_root: flows,
            models_cache: Mutex::new(HashMap::new()),
            allowed_hosts: AllowedHosts::for_bind("127.0.0.1:8787".parse().unwrap()),
            auth: Default::default(),
            agent_tokens: Default::default(),
            local_endpoint: String::new(),
            update: Default::default(),
        });
        let run = boot_flow(state.clone(), &yaml, Some(path), vec![], None)
            .await
            .unwrap();
        (state, run, dir)
    }

    async fn wait_done(state: &std::sync::Arc<AppState>, run: &str, node: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(8), async {
            loop {
                let snap = lookup(state, run).unwrap().emitter.snapshot();
                if snap.nodes[node].status == TaskStatus::Done {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn compare_endpoint_serves_the_resolved_report_and_writes_its_cache() {
        let root = std::env::temp_dir().join(crate::artifacts::new_run_id("compare-api-ok-root"));
        let flow = valid_compare_flow(&root);
        let (state, run, dir) = boot_fixture(flow, "compare-api-ok").await;
        wait_done(&state, &run, "compare").await;
        let Json(report) = get_compare(
            State(state.clone()),
            AxPath((run.clone(), "compare".into())),
        )
        .await
        .unwrap();
        assert_eq!(report.state, crate::compare::CompareState::Ok);
        assert_eq!(report.analysis, "analysis prose");
        assert_eq!(report.sources.len(), 2);
        assert_eq!(report.ideas.len(), 1);
        assert_eq!(report.ideas[0].quotes.len(), 2);
        assert!(report.ideas[0]
            .quotes
            .iter()
            .all(|q| q.match_kind == crate::compare::AnchorMatch::Exact && q.start == Some(0)));
        assert_eq!(report.fixes.sent, 0);
        let handle = lookup(&state, &run).unwrap();
        let cache = handle
            .tracked
            .art
            .dirs
            .task_dir("compare")
            .join("compare.json");
        assert!(tokio::fs::metadata(&cache).await.is_ok(), "cache written");
        let cached: serde_json::Value =
            serde_json::from_str(&tokio::fs::read_to_string(&cache).await.unwrap()).unwrap();
        assert_eq!(cached["turn"], serde_json::json!(report.turn));
        assert!(cached["sources_sha256"].as_str().unwrap().len() == 64);
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
