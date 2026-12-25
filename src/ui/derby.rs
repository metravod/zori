use super::*;
use axum::response::Response;

fn text_response(text: Vec<u8>) -> Response {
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
    let compact = m.emitter.persistence_snapshot();
    let Some(task_node) = compact.nodes.get(&node) else {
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
        .unwrap_or_else(|| crate::derby::task_blinding(&id, &task));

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
        if part == "patch" && !task.run_arm_ids().is_empty() {
            // A run arm's "dep" is a compared run id: its patch is the
            // concatenated terminal result.patches of THAT run.
            let run_dir = run_root
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| run_root.clone())
                .join(crate::artifacts::sanitize_component(&dep));
            return match crate::derby::run_arm_patch_bundle(&run_dir) {
                Some(text) => Ok(text_response(text.into_bytes())),
                None => Err(ApiError(
                    StatusCode::NOT_FOUND,
                    "no patch: compared run produced no terminal patches".to_string(),
                )),
            };
        }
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
        let dir = if part == "check" {
            crate::derby::check_dir(&run_root, &node, &dep)
        } else {
            dir
        };
        let text = tokio::fs::read(dir.join(file))
            .await
            .map_err(|_| ApiError(StatusCode::NOT_FOUND, missing.to_string()))?;
        return Ok(text_response(text));
    }

    let arm_tasks = m.tracked.derby_arm_tasks(&task);
    let mut scan_ids = task.depends_on.clone();
    scan_ids.push(node.clone());
    for dep in &task.depends_on {
        scan_ids.extend(crate::derby::arm_member_ids(dep, &arm_tasks));
    }
    scan_ids.sort();
    scan_ids.dedup();
    let snap = m
        .emitter
        .try_snapshot_hydrating(scan_ids.iter().map(String::as_str))
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let tasks = arm_tasks;
    let report = crate::derby::build_report(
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

    if query.get("as").map(String::as_str) == Some("compare") {
        return Ok(Json(crate::derby::synthesize_compare(&report)).into_response());
    }
    Ok(Json(report).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Flow;
    use std::collections::BTreeMap;

    fn task(id: &str, harness: &str, deps: &[&str], view: Option<&str>) -> Task {
        Task {
            role: None,
            read_only: false,
            check: None,
            condition: None,
            arm: None,
            runs: vec![],
            run_conditions: BTreeMap::new(),
            check_repeats: None,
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
            chat: None,
            team_context: None,
        }
    }

    async fn fixture(view: Option<&str>) -> (std::sync::Arc<AppState>, String, PathBuf) {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("derby-api"));
        let flow = Flow {
            mode: crate::config::FlowMode::Pipeline,
            crew: None,
            orchestration: None,
            skills: vec![],
            skills_dirs: vec![],
            team_context: None,
            watchdog: None,
            name: "derby-api".into(),
            harnesses: BTreeMap::new(),
            inputs: BTreeMap::new(),
            cwd: None,
            permission_mode: None,
            default_timeout_secs: None,
            max_parallel: None,
            tasks: vec![
                task("a", "echo", &[], None),
                task("b", "echo", &[], None),
                task("derby", "echo", &["a", "b"], view),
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
        state.drivers.closed().await;
        let writer = runs_guard(&state.runs)[&run].persister.clone();
        assert!(writer.flush().await);
        (state, run, dir)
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
        assert!(report.arms.iter().all(|a| a.diff.files.is_none()));
        assert!(!report.check.ran);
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
