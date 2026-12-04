use super::*;
use axum::response::Response;
use std::collections::BTreeMap;

/// The on-disk cache envelope. As with compare, the cache is an optimisation
/// only: turn plus the digest of every arm's output/result/check artifacts
/// must match before it is served.
#[derive(Debug, Serialize, Deserialize)]
struct DerbyCache {
    turn: Option<usize>,
    arms_sha256: String,
    report: crate::derby::Report,
}

fn latest_block_turn(node: &crate::state::TaskNode) -> Option<usize> {
    node.turns
        .iter()
        .enumerate()
        .rev()
        .find(|(_, turn)| {
            turn.role == crate::state::Role::Agent && crate::derby::extract(&turn.text).is_some()
        })
        .map(|(index, _)| index)
}

fn artifact_text(run_root: &Path, dep: &str, name: &str) -> String {
    std::fs::read_to_string(
        run_root
            .join("tasks")
            .join(crate::artifacts::sanitize_component(dep))
            .join(name),
    )
    .unwrap_or_default()
}

fn arms_digest(run_root: &Path, deps: &[String], snap: &RunState) -> String {
    let mut keyed = String::new();
    for dep in deps {
        let output = snap.nodes.get(dep).map(|n| n.output.as_str()).unwrap_or("");
        keyed.push_str(dep);
        keyed.push('\0');
        keyed.push_str(&crate::artifacts::sha256_hex(output.as_bytes()));
        keyed.push('\0');
        for name in ["result.json", "check.json"] {
            keyed.push_str(&crate::artifacts::sha256_hex(
                artifact_text(run_root, dep, name).as_bytes(),
            ));
            keyed.push('\0');
        }
        keyed.push('\n');
    }
    crate::artifacts::sha256_hex(keyed.as_bytes())
}

fn arm_tasks(tracked: &TrackedRun, task: &Task) -> BTreeMap<String, Task> {
    task.depends_on
        .iter()
        .filter_map(|dep| tracked.task(dep).map(|t| (dep.clone(), t)))
        .collect()
}

fn text_response(text: String) -> Response {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        text,
    )
        .into_response()
}

/// `GET /api/runs/:id/derby/:node` plus `?as=compare`, `?part=patch&arm=A`
/// and `?part=check&arm=A`. The JSON report is recomputed from turns and
/// artifacts, un-blinded only at this operator-facing boundary.
pub(super) async fn get_derby(
    State(state): State<std::sync::Arc<AppState>>,
    AxPath((id, node)): AxPath<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let m = lookup(&state, &id)?;
    let snap = m.emitter.snapshot();
    let Some(task_node) = snap.nodes.get(&node) else {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")));
    };
    let task = m.tracked.task(&node);
    if task.as_ref().and_then(|t| t.view.as_deref()) != Some("derby") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("node '{node}' is not a derby node (no view: derby)"),
        ));
    }
    let task = task.expect("checked above");
    let run_root = m.tracked.art.dirs.root().to_path_buf();
    let blind = task_node
        .derby
        .as_ref()
        .filter(|mark| !mark.blinding.is_empty())
        .map(|mark| mark.blinding.clone())
        .unwrap_or_else(|| crate::derby::blinding(&id, &node, &task.depends_on));

    if let Some(part) = query.get("part") {
        let letter = query.get("arm").map(String::as_str).unwrap_or("");
        let Some(dep) = blind
            .iter()
            .find(|b| b.letter == letter)
            .map(|b| b.dep.clone())
        else {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                format!("no derby arm '{letter}'"),
            ));
        };
        let dir = run_root
            .join("tasks")
            .join(crate::artifacts::sanitize_component(&dep));
        let (file, missing) = match part.as_str() {
            "patch" => ("result.patch", "no patch: arm used the scratch workspace"),
            "check" => ("check.log", "no check log for this arm"),
            _ => {
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    format!("unknown derby part '{part}'"),
                ))
            }
        };
        let text = tokio::fs::read_to_string(dir.join(file))
            .await
            .map_err(|_| ApiError(StatusCode::NOT_FOUND, missing.to_string()))?;
        return Ok(text_response(text));
    }

    let turn = latest_block_turn(task_node);
    let digest = arms_digest(&run_root, &task.depends_on, &snap);
    let dir = m.tracked.art.dirs.task_dir(&node);
    let path = dir.join("derby.json");
    let mut report = None;
    if let Ok(text) = tokio::fs::read_to_string(&path).await {
        if let Ok(cache) = serde_json::from_str::<DerbyCache>(&text) {
            if cache.turn == turn && cache.arms_sha256 == digest {
                report = Some(cache.report);
            }
        }
    }
    let report = match report {
        Some(report) => report,
        None => {
            let tasks = arm_tasks(&m.tracked, &task);
            let built = crate::derby::build_report(
                &id,
                &node,
                &task,
                &m.tracked.flow,
                &snap,
                &run_root,
                &tasks,
                epoch_secs(),
            )
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("no node '{node}'")))?;
            let cache = DerbyCache {
                turn,
                arms_sha256: digest,
                report: built.clone(),
            };
            if let Ok(bytes) = serde_json::to_vec_pretty(&cache) {
                let _ = tokio::fs::create_dir_all(&dir).await;
                let tmp = dir.join("derby.json.tmp");
                if tokio::fs::write(&tmp, bytes).await.is_ok() {
                    let _ = tokio::fs::rename(&tmp, &path).await;
                }
            }
            built
        }
    };

    if query.get("as").map(String::as_str) == Some("compare") {
        return Ok(Json(crate::derby::synthesize_compare(&report)).into_response());
    }
    Ok(Json(report).into_response())
}

fn epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Flow;

    fn task(id: &str, harness: &str, deps: &[&str], view: Option<&str>) -> Task {
        Task {
            check: None,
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
            cwd: None,
            env: BTreeMap::new(),
            args: vec![],
            timeout_secs: None,
            optional: false,
            pos: None,
            workspace: None,
            chat: None,
        }
    }

    async fn fixture(view: Option<&str>) -> (std::sync::Arc<AppState>, String, PathBuf) {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("derby-api"));
        let flow = Flow {
            skills: vec![],
            skills_dirs: vec![],
            watchdog: None,
            name: "derby-api".into(),
            harnesses: BTreeMap::new(),
            inputs: BTreeMap::new(),
            cwd: None,
            default_timeout_secs: None,
            max_parallel: None,
            tasks: vec![
                task("a", "echo", &[], None),
                task("b", "echo", &[], None),
                task("derby", "echo", &["a", "b"], view),
            ],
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
            update: Default::default(),
        });
        let run = boot_flow(state.clone(), &yaml, Some(path), vec![], None)
            .await
            .unwrap();
        (state, run, dir)
    }

    async fn settle(state: &std::sync::Arc<AppState>, run: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let snap = lookup(state, run).unwrap().emitter.snapshot();
                if snap.nodes["derby"].status == TaskStatus::Done {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn derby_endpoint_rejects_a_non_derby_node() {
        let (state, run, dir) = fixture(None).await;
        let err = get_derby(
            State(state),
            AxPath((run, "derby".into())),
            Query(HashMap::new()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);
        assert!(err.1.contains("not a derby node"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn derby_endpoint_reports_missing_but_fills_unblinded_arms_and_cache() {
        let (state, run, dir) = fixture(Some("derby")).await;
        settle(&state, &run).await;
        let response = get_derby(
            State(state.clone()),
            AxPath((run.clone(), "derby".into())),
            Query(HashMap::new()),
        )
        .await
        .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let report: crate::derby::Report = serde_json::from_slice(&body).unwrap();
        assert_eq!(report.state, crate::compare::CompareState::Missing);
        assert_eq!(report.arms.len(), 2);
        assert!(report.arms.iter().any(|a| a.id == "a"));
        assert!(report.arms.iter().any(|a| a.id == "b"));
        assert!(report
            .arms
            .iter()
            .all(|a| a.letter == "A" || a.letter == "B"));
        assert_eq!(report.fixes.max, crate::derby::MAX_DERBY_FIXES);
        let cache = lookup(&state, &run)
            .unwrap()
            .tracked
            .art
            .dirs
            .task_dir("derby")
            .join("derby.json");
        assert!(cache.is_file(), "derby.json cache was not written");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn derby_endpoint_synthesizes_compare_shape() {
        let (state, run, dir) = fixture(Some("derby")).await;
        settle(&state, &run).await;
        let query = HashMap::from([("as".to_string(), "compare".to_string())]);
        let response = get_derby(State(state), AxPath((run, "derby".into())), Query(query))
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(value.get("sources").is_some(), "{value}");
        assert!(value.get("ideas").is_some(), "{value}");
        assert!(value.get("arms").is_none(), "derby root leaked: {value}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn derby_artifact_part_is_plain_text_or_404() {
        let (state, run, dir) = fixture(Some("derby")).await;
        settle(&state, &run).await;
        let query = HashMap::from([
            ("part".to_string(), "patch".to_string()),
            ("arm".to_string(), "A".to_string()),
        ]);
        let err = get_derby(State(state), AxPath((run, "derby".into())), Query(query))
            .await
            .unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
