use super::*;

/// Env var names a child receives, for `meta.json` — names only, never values.
pub(super) fn env_keys(conn: &Connector, task: &Task) -> Vec<String> {
    let mut keys: Vec<String> = conn.env.keys().cloned().collect();
    for k in task.env.keys() {
        if !keys.contains(k) {
            keys.push(k.clone());
        }
    }
    let mut controlled = vec![
        "ZORI_RUN_DIR",
        "ZORI_TASK_DIR",
        "ZORI_TASK_WORK",
        "ZORI_PROJECT_DIR",
        "ZORI_OWNED_DIR",
        "ZORI_TMPDIR",
        "TMPDIR",
        "ZORI_BUILD_DIR",
        "CARGO_TARGET_DIR",
        crate::control::ENV_RUN_ID,
        crate::control::ENV_NODE_ID,
    ];
    if cfg!(windows) {
        controlled.push("TEMP");
        controlled.push("TMP");
    }
    for k in controlled {
        if !keys.iter().any(|e| e == k) {
            keys.push(k.to_string());
        }
    }
    keys
}

/// Merge flow inputs with CLI overrides (CLI wins).
pub(super) fn resolved_inputs(flow: &Flow, extra: &[(String, String)]) -> HashMap<String, String> {
    let mut inputs: HashMap<String, String> = flow
        .inputs
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    for (k, v) in extra {
        inputs.insert(k.clone(), v.clone());
    }
    inputs
}

pub(crate) fn connector_for(flow: &Flow, task: &Task) -> Result<Connector> {
    let ov = flow.harnesses.get(&task.harness);
    connectors::resolve(&task.harness, ov)
}

/// Resolve the approval policy exactly as execution does. The order is part
/// of the security contract for nested orchestration: an explicit semantic
/// mode wins, then the legacy one-shot OpenCode `--auto` boolean, then the
/// flow default (with `None` meaning the harness default, historically Bypass).
pub(crate) fn effective_permission_mode(
    flow: &Flow,
    task: &Task,
) -> Option<crate::config::PermissionMode> {
    let legacy_opencode_mode = connector_for(flow, task).ok().and_then(|conn| {
        (conn.id == "opencode" && conn.acp)
            .then(|| {
                connectors::opencode_legacy_auto_mode(&task.args)
                    .or_else(|| connectors::opencode_legacy_auto_mode(&conn.extra_args))
            })
            .flatten()
    });
    task.permission_mode
        .or(legacy_opencode_mode)
        .or(flow.permission_mode)
}

/// Overlay spawn env pairs with last-wins semantics made explicit. Relying
/// on duplicate keys in `Command::env` would make the security/order contract
/// platform-dependent and much harder to audit.
pub(super) fn extend_env_pairs(base: &mut Vec<(String, String)>, overlay: Vec<(String, String)>) {
    for (key, value) in overlay {
        base.retain(|(existing, _)| existing != &key);
        base.push((key, value));
    }
}

/// Merge connector-level and task-level env into spawn pairs (task wins).
pub(crate) fn env_pairs(conn: &Connector, task: &Task) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = conn
        .env
        .iter()
        .map(|(k, val)| (k.clone(), val.clone()))
        .collect();
    for (k, val) in &task.env {
        v.retain(|(ek, _)| ek != k);
        v.push((k.clone(), val.clone()));
    }
    v
}
