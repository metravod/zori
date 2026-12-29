//! Runtime CLI client for controlling live runs (`zori ui`) and inspecting
//! runs on disk. Serves both human operators (`zori runs`, `zori node`,
//! `zori wait`) and agents running inside a node (`zori whoami`, `zori team`,
//! `zori context`, `zori output`, `zori fleet`).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::artifacts;
use crate::config::{Flow, Task};
use crate::control::{self, ENV_ENDPOINT, ENV_NODE_ID, ENV_RUN_ID, ENV_TOKEN};
use crate::fleet::FleetEntry;
use crate::husky::Husky;
use crate::state::{AgentMessage, RunState, RunStatus, TaskNode, TaskStatus};
use crate::team::{self, TeamContext, TeamMember};

/// Shared connection/output options for runtime CLI commands.
#[derive(Debug, Clone, Default)]
pub struct RuntimeOpts {
    pub endpoint: Option<String>,
    pub token: Option<String>,
    pub runs_root: Option<PathBuf>,
    pub json: bool,
}

impl RuntimeOpts {
    pub fn runs_root(&self) -> PathBuf {
        self.runs_root
            .clone()
            .or_else(|| std::env::var_os(artifacts::RUNS_ROOT_ENV).map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("zori-runs"))
    }

    pub fn resolved_token(&self) -> Option<String> {
        self.token
            .clone()
            .filter(|t| !t.trim().is_empty())
            .or_else(|| non_empty_env(ENV_TOKEN))
            .or_else(|| non_empty_env("ZORI_AUTH_TOKEN"))
    }

    pub fn resolved_endpoint(&self) -> Option<String> {
        if let Some(ep) = self
            .endpoint
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| non_empty_env(ENV_ENDPOINT))
        {
            return Some(ep.trim_end_matches('/').to_string());
        }
        control::discover_control(&self.runs_root())
            .map(|meta| meta.endpoint.trim_end_matches('/').to_string())
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Summary row for `zori runs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunListItem {
    pub run_id: String,
    pub flow_name: String,
    pub status: String,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_at: Option<u64>,
    pub nodes: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Thin HTTP + disk-fallback client for runtime CLI commands.
pub struct RuntimeClient {
    endpoint: Option<String>,
    token: Option<String>,
    runs_root: PathBuf,
    agent: ureq::Agent,
}

impl RuntimeClient {
    pub fn new(opts: &RuntimeOpts) -> Self {
        let cfg = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build();
        Self {
            endpoint: opts.resolved_endpoint(),
            token: opts.resolved_token(),
            runs_root: opts.runs_root(),
            agent: cfg.into(),
        }
    }

    fn streaming_agent(timeout: Option<Duration>) -> ureq::Agent {
        let cfg = ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(timeout)
            .http_status_as_error(false)
            .build();
        cfg.into()
    }

    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref()
    }

    fn require_endpoint(&self) -> Result<&str> {
        self.endpoint.as_deref().ok_or_else(|| {
            anyhow!(
                "no live zori console found (checked --endpoint, {ENV_ENDPOINT}, and {})",
                control::control_file_path(&self.runs_root).display()
            )
        })
    }

    fn get_json<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T> {
        let base = self.require_endpoint()?;
        let url = format!("{base}{path}");
        let mut req = self.agent.get(&url);
        if let Some(tok) = &self.token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let mut resp = req.call().with_context(|| format!("GET {url}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .read_to_string()
            .with_context(|| format!("reading response from GET {url}"))?;
        if !(200..300).contains(&status) {
            return Err(http_status_error(status, &text));
        }
        serde_json::from_str(&text).with_context(|| format!("parsing JSON from GET {url}"))
    }

    fn post_json<T: for<'de> Deserialize<'de>>(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T> {
        let base = self.require_endpoint()?;
        let url = format!("{base}{path}");
        let mut req = self
            .agent
            .post(&url)
            .header("Content-Type", "application/json");
        if let Some(tok) = &self.token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let payload = serde_json::to_string(body).context("encoding request JSON")?;
        let mut resp = req.send(payload).with_context(|| format!("POST {url}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .read_to_string()
            .with_context(|| format!("reading response from POST {url}"))?;
        if !(200..300).contains(&status) {
            return Err(http_status_error(status, &text));
        }
        serde_json::from_str(&text).with_context(|| format!("parsing JSON from POST {url}"))
    }

    fn post_bytes(&self, path: &str, bytes: &[u8]) -> Result<serde_json::Value> {
        let base = self.require_endpoint()?;
        let url = format!("{base}{path}");
        let mut req = self
            .agent
            .post(&url)
            .header("Content-Type", "application/octet-stream");
        if let Some(tok) = &self.token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let mut resp = req.send(bytes).with_context(|| format!("POST {url}"))?;
        let status = resp.status().as_u16();
        let text = resp
            .body_mut()
            .read_to_string()
            .with_context(|| format!("reading response from POST {url}"))?;
        if !(200..300).contains(&status) {
            return Err(http_status_error(status, &text));
        }
        serde_json::from_str(&text).with_context(|| format!("parsing JSON from POST {url}"))
    }

    fn get_bytes(&self, path: &str) -> Result<Vec<u8>> {
        let base = self.require_endpoint()?;
        let url = format!("{base}{path}");
        let mut req = self.agent.get(&url);
        if let Some(tok) = &self.token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let mut resp = req.call().with_context(|| format!("GET {url}"))?;
        let status = resp.status().as_u16();
        let bytes = resp
            .body_mut()
            .read_to_vec()
            .with_context(|| format!("reading bytes from GET {url}"))?;
        if !(200..300).contains(&status) {
            let text = String::from_utf8_lossy(&bytes);
            return Err(http_status_error(status, &text));
        }
        Ok(bytes)
    }

    /// List runs: prefers live server, falls back to scanning `runs_root/*/state.json`.
    pub fn list_runs(&self) -> Result<Vec<RunListItem>> {
        if self.endpoint.is_some() {
            match self.get_json::<Vec<RunListItem>>("/api/runs") {
                Ok(mut items) => {
                    for item in &mut items {
                        item.source = Some("live".into());
                    }
                    return Ok(items);
                }
                Err(e) if self.explicit_endpoint_error(&e) => return Err(e),
                Err(_) => {}
            }
        }
        list_runs_from_disk(&self.runs_root)
    }

    /// Load a run's `RunState`: prefers live server, falls back to disk.
    pub fn get_run(&self, run_id: &str) -> Result<RunState> {
        validate_path_segment("run id", run_id)?;
        if self.endpoint.is_some() {
            match self.get_json::<RunState>(&format!("/api/runs/{run_id}")) {
                Ok(state) => return Ok(state),
                Err(e) if self.explicit_endpoint_error(&e) => return Err(e),
                Err(e) => {
                    // Disk fallback is legitimate only when the live console
                    // cannot answer for this run at all: the server is
                    // unreachable (stale control file, no HTTP status) or it
                    // does not manage the run (404). Any other HTTP response
                    // is authoritative — in particular a 500 strict-hydration
                    // storage failure must never be masked by a best-effort
                    // disk reread, which could present fabricated empty
                    // payloads or stale data as a successful answer.
                    if !matches!(http_error_status(&e), None | Some(404)) {
                        return Err(e);
                    }
                }
            }
        }
        load_run_from_disk(&self.runs_root, run_id)
    }

    /// Load a run's effective `Flow`: prefers live server, falls back to disk.
    pub fn get_flow(&self, run_id: &str, state: &RunState) -> Option<Flow> {
        if validate_path_segment("run id", run_id).is_ok() && self.endpoint.is_some() {
            if let Ok(flow) = self.get_json::<Flow>(&format!("/api/runs/{run_id}/flow")) {
                return Some(flow);
            }
        }
        load_flow_from_disk(state)
    }

    /// Fetch the node transcript from the live server (if available).
    pub fn get_transcript(&self, run_id: &str, node: &str) -> Result<serde_json::Value> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("node id", node)?;
        self.get_json(&format!("/api/runs/{run_id}/transcript/{node}"))
    }

    /// Fetch the server's live team context for a node. Built server-side so
    /// boot-time input overrides are reflected in the reported goal.
    pub fn get_team_context(&self, run_id: &str, node: &str) -> Result<TeamContext> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("node id", node)?;
        self.get_json(&format!("/api/runs/{run_id}/team-context/{node}"))
    }

    /// Fetch fleet models + huskies: prefers live server, falls back to `~/.zori/fleet.json`.
    pub fn get_fleet(&self) -> Result<serde_json::Value> {
        if self.endpoint.is_some() {
            if let Ok(v) = self.get_json::<serde_json::Value>("/api/fleet") {
                return Ok(v);
            }
        }
        let shape = crate::fleet::load_all();
        // Keep the same shape as the live `/api/fleet` response: personal
        // huskies under `huskies`, compiled-in presets under `builtin_huskies`.
        let builtin_huskies = crate::husky::builtins()
            .into_iter()
            .map(|husky| {
                let mut value = serde_json::to_value(husky).expect("husky serializes");
                value["builtin"] = json!(true);
                value
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "models": shape.models,
            "huskies": shape.huskies,
            "builtin_huskies": builtin_huskies,
        }))
    }

    pub fn spawn_node(&self, run_id: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
        validate_path_segment("run id", run_id)?;
        self.post_json(&format!("/api/runs/{run_id}/spawn"), body)
    }

    pub fn submit_verdict(
        &self,
        run_id: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        validate_path_segment("run id", run_id)?;
        self.post_json(&format!("/api/runs/{run_id}/verdict"), body)
    }

    pub fn send_message(&self, run_id: &str, to: &str, body: &str) -> Result<AgentMessage> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("node id", to)?;
        let resp: serde_json::Value = self.post_json(
            &format!("/api/runs/{run_id}/messages"),
            &json!({ "to": to, "body": body }),
        )?;
        let msg = resp
            .get("message")
            .cloned()
            .ok_or_else(|| anyhow!("missing 'message' field in server response"))?;
        serde_json::from_value(msg).context("parsing message from server response")
    }

    pub fn list_messages(
        &self,
        run_id: &str,
        to: Option<&str>,
        unread: bool,
        all: bool,
        mark_read: bool,
    ) -> Result<Vec<AgentMessage>> {
        validate_path_segment("run id", run_id)?;
        if let Some(t) = to {
            validate_path_segment("node id", t)?;
        }
        if self.endpoint.is_some() {
            let mut params = Vec::new();
            if let Some(t) = to {
                params.push(format!("to={t}"));
            }
            if unread {
                params.push("unread=true".to_string());
            }
            if all {
                params.push("all=true".to_string());
            }
            if mark_read {
                params.push("mark_read=true".to_string());
            }
            let path = if params.is_empty() {
                format!("/api/runs/{run_id}/messages")
            } else {
                format!("/api/runs/{run_id}/messages?{}", params.join("&"))
            };
            match self.get_json::<serde_json::Value>(&path) {
                Ok(resp) => {
                    let list = resp.get("messages").cloned().unwrap_or_else(|| json!([]));
                    return serde_json::from_value(list)
                        .context("parsing messages from server response");
                }
                Err(e) if self.explicit_endpoint_error(&e) || mark_read => return Err(e),
                Err(_) => {}
            }
        }
        if mark_read {
            bail!(
                "--mark-read requires a live zori console (checked --endpoint, {ENV_ENDPOINT}, and {})",
                control::control_file_path(&self.runs_root).display()
            );
        }
        let state = load_run_from_disk(&self.runs_root, run_id)?;
        let effective_to = if all { None } else { to };
        Ok(state
            .messages
            .into_iter()
            .filter(|m| effective_to.is_none_or(|t| m.to == t) && (!unread || m.read_at.is_none()))
            .collect())
    }

    pub fn list_actions(&self, run_id: &str) -> Result<Vec<serde_json::Value>> {
        validate_path_segment("run id", run_id)?;
        self.get_json(&format!("/api/runs/{run_id}/actions"))
    }

    pub fn decide_action(
        &self,
        run_id: &str,
        action_id: &str,
        decision: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("action id", action_id)?;
        self.post_json(
            &format!("/api/runs/{run_id}/actions/{action_id}/{decision}"),
            body,
        )
    }

    pub fn stop_run(&self, run_id: &str, node: Option<&str>) -> Result<RunState> {
        validate_path_segment("run id", run_id)?;
        let body = match node {
            Some(n) => {
                validate_path_segment("node id", n)?;
                json!({ "node": n })
            }
            None => json!({}),
        };
        self.post_json(&format!("/api/runs/{run_id}/stop"), &body)
    }

    pub fn steer_node(&self, run_id: &str, node: &str, text: &str) -> Result<RunState> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("node id", node)?;
        self.post_json(
            &format!("/api/runs/{run_id}/steer"),
            &json!({ "node": node, "text": text }),
        )
    }

    pub fn rerun_node(&self, run_id: &str, node: &str) -> Result<RunState> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("node id", node)?;
        self.post_json(
            &format!("/api/runs/{run_id}/rerun"),
            &json!({ "node": node }),
        )
    }

    pub fn unblock_node(&self, run_id: &str, node: &str, without: &[String]) -> Result<RunState> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("node id", node)?;
        for dep in without {
            validate_path_segment("dependency id", dep)?;
        }
        self.post_json(
            &format!("/api/runs/{run_id}/unblock"),
            &json!({ "node": node, "without": without }),
        )
    }

    pub fn answer_node(
        &self,
        run_id: &str,
        node: &str,
        text: &str,
        question_id: Option<usize>,
    ) -> Result<RunState> {
        validate_path_segment("run id", run_id)?;
        validate_path_segment("node id", node)?;
        let mut body = json!({ "node": node, "text": text });
        if let Some(qid) = question_id {
            body["question_id"] = json!(qid);
        }
        self.post_json(&format!("/api/runs/{run_id}/answer"), &body)
    }

    pub fn patch_graph(&self, run_id: &str, patch: &serde_json::Value) -> Result<RunState> {
        validate_path_segment("run id", run_id)?;
        self.post_json(&format!("/api/runs/{run_id}/patch"), patch)
    }

    pub fn agent_whoami(&self) -> Option<serde_json::Value> {
        self.endpoint.as_ref()?;
        self.get_json::<serde_json::Value>("/api/agent/whoami").ok()
    }

    /// Subscribe to `/api/runs/:id/events` SSE stream and invoke `on_state`
    /// for each snapshot until `on_state` returns `Ok(true)` (stop) or the
    /// stream/timeout ends. Returns `Ok(true)` if the predicate fired,
    /// `Ok(false)` if the stream ended or timed out first.
    pub fn stream_events<F>(
        &self,
        run_id: &str,
        timeout: Option<Duration>,
        mut on_state: F,
    ) -> Result<bool>
    where
        F: FnMut(RunState) -> Result<bool>,
    {
        validate_path_segment("run id", run_id)?;
        let base = self.require_endpoint()?;
        let url = format!("{base}/api/runs/{run_id}/events");
        let agent = Self::streaming_agent(timeout);
        let mut req = agent.get(&url).header("Accept", "text/event-stream");
        if let Some(tok) = &self.token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Timeout(_)) => return Ok(false),
            Err(e) => return Err(anyhow!("GET {url}: {e}")),
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            let text = resp.into_body().read_to_string().unwrap_or_default();
            bail!("{}", format_http_error(status, &text));
        }

        let started = Instant::now();
        let mut reader = BufReader::new(resp.into_body().into_reader());
        let mut line = String::new();
        let mut data_buf = String::new();
        loop {
            if let Some(limit) = timeout {
                if started.elapsed() >= limit {
                    return Ok(false);
                }
            }
            line.clear();
            let n = match reader.read_line(&mut line) {
                Ok(n) => n,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Ok(false);
                }
                Err(e) => return Err(e).with_context(|| format!("reading SSE stream {url}")),
            };
            if n == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
            if trimmed.is_empty() {
                if !data_buf.is_empty() {
                    let snap: RunState = serde_json::from_str(&data_buf)
                        .with_context(|| format!("parsing SSE snapshot from {url}"))?;
                    data_buf.clear();
                    if on_state(snap)? {
                        return Ok(true);
                    }
                }
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("data:") {
                if !data_buf.is_empty() {
                    data_buf.push('\n');
                }
                data_buf.push_str(rest.trim_start());
            }
        }
        Ok(false)
    }

    fn explicit_endpoint_error(&self, err: &anyhow::Error) -> bool {
        let msg = format!("{err:#}");
        msg.contains("HTTP 401") || msg.contains("HTTP 403")
    }
}

fn validate_path_segment(label: &str, value: &str) -> Result<()> {
    let valid = !value.is_empty()
        && value != "."
        && value != ".."
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    anyhow::ensure!(
        valid,
        "invalid {label} '{value}' (expected letters, digits, '-', '_' or '.')"
    );
    Ok(())
}

/// HTTP failure returned by a live console. Unlike a transport error (server
/// unreachable, stale control file), a status response means the server is
/// alive and its answer is authoritative, so callers can decide not to mask
/// it with an offline disk fallback. The rendered message keeps the exact
/// `HTTP <status>: <body>` shape operators already see.
#[derive(Debug)]
struct HttpStatusError {
    status: u16,
    rendered: String,
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.rendered)
    }
}

impl std::error::Error for HttpStatusError {}

fn http_status_error(status: u16, body: &str) -> anyhow::Error {
    HttpStatusError {
        status,
        rendered: format_http_error(status, body),
    }
    .into()
}

fn http_error_status(err: &anyhow::Error) -> Option<u16> {
    err.downcast_ref::<HttpStatusError>()
        .map(|error| error.status)
}

fn format_http_error(status: u16, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(msg) = val.get("error").and_then(|e| e.as_str()) {
            if let Some(code) = val.get("code").and_then(|c| c.as_str()) {
                return format!("HTTP {status} [{code}]: {msg}");
            }
            return format!("HTTP {status}: {msg}");
        }
    }
    let brief = body.trim();
    if brief.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {brief}")
    }
}

// --------------------------------------------------------------------------
// Disk fallback helpers (for read-only commands when zori ui is not running)
// --------------------------------------------------------------------------

fn list_runs_from_disk(runs_root: &Path) -> Result<Vec<RunListItem>> {
    let mut items: Vec<((u64, u64, u64), RunListItem)> = Vec::new();
    let entries = match std::fs::read_dir(runs_root) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(e).with_context(|| format!("reading runs dir {}", runs_root.display()))
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let state_path = path.join("state.json");
        if !state_path.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&state_path) else {
            continue;
        };
        let Ok(s) = serde_json::from_str::<RunState>(&raw) else {
            continue;
        };
        let key = s.activity_order_key();
        items.push((
            key,
            RunListItem {
                run_id: s.run_id,
                flow_name: s.flow_name,
                status: format!("{:?}", s.status).to_lowercase(),
                updated_at: s.updated_at,
                created_at: Some(key.1),
                activity_at: Some(key.0),
                nodes: s.nodes.len(),
                source: Some("disk".into()),
            },
        ));
    }
    items.sort_by(|(key_a, a), (key_b, b)| key_b.cmp(key_a).then_with(|| b.run_id.cmp(&a.run_id)));
    Ok(items.into_iter().map(|(_, item)| item).collect())
}

fn resolve_run_dir(runs_root: &Path, run_id: &str) -> Option<PathBuf> {
    if let Some(env_dir) = non_empty_env("ZORI_RUN_DIR") {
        let p = PathBuf::from(env_dir);
        if p.file_name().and_then(|n| n.to_str()) == Some(run_id) && p.is_dir() {
            return Some(p);
        }
    }
    let candidate = runs_root.join(run_id);
    if candidate.is_dir() {
        return Some(candidate);
    }
    None
}

fn load_run_from_disk(runs_root: &Path, run_id: &str) -> Result<RunState> {
    let dir = resolve_run_dir(runs_root, run_id).ok_or_else(|| {
        anyhow!(
            "run '{run_id}' not found on live server or under {}",
            runs_root.display()
        )
    })?;
    let state_path = dir.join("state.json");
    if state_path.is_file() {
        let raw = std::fs::read_to_string(&state_path)
            .with_context(|| format!("reading {}", state_path.display()))?;
        let mut state: RunState = serde_json::from_str(&raw)
            .with_context(|| format!("parsing {}", state_path.display()))?;
        // The embedded absolute out_dir is provenance from the original
        // machine/run. A copy inspected through --runs-root must hydrate its
        // own journals, never the original directory named by the snapshot.
        state.out_dir = Some(crate::artifacts::absolute(&dir));
        // `runs list` parses the same bounded file without hydrating. This
        // explicit single-run inspection path is the lazy point at which the
        // offline CLI materializes journal-backed transcripts/output. The
        // read is strict, mirroring `GET /api/runs/:id` on the live console:
        // a missing or corrupt journal is an error, never a successfully
        // rendered empty payload.
        crate::state::hydrate_run_details_selective_strict(&dir, &mut state, None)
            .with_context(|| format!("hydrating detail journals for run '{run_id}'"))?;
        return Ok(state);
    }
    // Headless `zori run` writes `manifest.json` without `state.json`.
    let manifest_path = dir.join("manifest.json");
    if manifest_path.is_file() {
        let raw = std::fs::read_to_string(&manifest_path)
            .with_context(|| format!("reading {}", manifest_path.display()))?;
        let manifest: artifacts::Manifest = serde_json::from_str(&raw)
            .with_context(|| format!("parsing {}", manifest_path.display()))?;
        return Ok(run_state_from_manifest(&dir, &manifest));
    }
    bail!(
        "run dir {} has neither state.json nor manifest.json",
        dir.display()
    )
}

fn run_state_from_manifest(dir: &Path, m: &artifacts::Manifest) -> RunState {
    let mut nodes: BTreeMap<String, TaskNode> = BTreeMap::new();
    for (id, entry) in &m.tasks {
        let mut node = TaskNode::new(
            id,
            &entry.harness,
            entry.model.clone(),
            entry.optional,
            entry.depends_on.clone(),
        );
        if let Some((nonce, attempt)) = entry.attempts.iter().next_back() {
            node.status = match attempt.status.as_str() {
                "done" => TaskStatus::Done,
                "failed" => TaskStatus::Failed,
                "skipped" => TaskStatus::Skipped,
                "stopped" => TaskStatus::Stopped,
                "running" => TaskStatus::Running,
                _ => TaskStatus::Pending,
            };
            node.exit_code = attempt.exit_code;
            node.started_at = attempt.started_at;
            node.finished_at = attempt.ended_at;
            let attempt_dir = dir
                .join("tasks")
                .join(artifacts::sanitize_component(id))
                .join(nonce);
            if let Ok(out) = std::fs::read_to_string(attempt_dir.join("out.txt")) {
                node.output = out;
            }
            if let Ok(err) = std::fs::read_to_string(attempt_dir.join("err.txt")) {
                node.stderr = err;
            }
        }
        nodes.insert(id.clone(), node);
    }
    let mut state = RunState {
        run_id: m.run_id.clone(),
        flow_name: m.flow_name.clone(),
        kind: m.kind,
        flow_path: dir.join("flow.yml"),
        out_dir: Some(dir.to_path_buf()),
        status: RunStatus::Running,
        levels: m.levels.clone(),
        nodes,
        is_chat: false,
        orchestration: None,
        pending_actions: Vec::new(),
        messages: Vec::new(),
        crew: None,
        acp_session_costs: BTreeMap::new(),
        created_at: 0,
        updated_at: 0,
        activity_at: None,
        rev: 0,
        // Manifest-only runs predate `origin`; the section() fallback still
        // files legacy `run-derby:*` judges under research.
        origin: None,
    };
    state.recompute_status();
    state
}

fn manifest_inputs_from_disk(state: &RunState) -> Option<HashMap<String, String>> {
    let dir = state.out_dir.as_ref()?;
    let raw = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    let manifest: artifacts::Manifest = serde_json::from_str(&raw).ok()?;
    Some(manifest.inputs.into_iter().collect())
}

fn load_flow_from_disk(state: &RunState) -> Option<Flow> {
    let mut candidates = Vec::new();
    if let Some(dir) = &state.out_dir {
        candidates.push(dir.join("flow.yml"));
    }
    candidates.push(state.flow_path.clone());
    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(mut flow) = serde_yaml::from_str::<Flow>(&text) {
                if !text.starts_with(crate::husky::SNAPSHOT_HEADER) {
                    let _ = crate::husky::expand(&mut flow);
                }
                return Some(flow);
            }
        }
    }
    None
}

// --------------------------------------------------------------------------
// Command handlers
// --------------------------------------------------------------------------

pub fn cmd_runs_list(opts: &RuntimeOpts) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let runs = client.list_runs()?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&runs)?);
        return Ok(());
    }
    if runs.is_empty() {
        println!("(no runs found)");
        return Ok(());
    }
    println!(
        "{:<34} {:<10} {:>5}  {:<24} SOURCE",
        "RUN ID", "STATUS", "NODES", "FLOW"
    );
    for r in &runs {
        println!(
            "{:<34} {:<10} {:>5}  {:<24} {}",
            r.run_id,
            r.status,
            r.nodes,
            r.flow_name,
            r.source.as_deref().unwrap_or("-")
        );
    }
    Ok(())
}

pub fn cmd_runs_show(opts: &RuntimeOpts, run_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.get_run(run_id)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
        return Ok(());
    }
    println!(
        "run: {}  flow: {}  status: {}",
        state.run_id,
        state.flow_name,
        run_status_label(state.status)
    );
    if let Some(dir) = &state.out_dir {
        println!("dir: {}", dir.display());
    }
    println!();
    print_nodes_table(&state);
    Ok(())
}

pub fn cmd_runs_watch(opts: &RuntimeOpts, run_id: &str, timeout_secs: Option<u64>) -> Result<i32> {
    let client = RuntimeClient::new(opts);
    let timeout = timeout_secs.map(Duration::from_secs);
    let mut prev_statuses: BTreeMap<String, TaskStatus> = BTreeMap::new();
    let mut prev_run_status: Option<RunStatus> = None;
    let mut final_status = None;

    let finished = client.stream_events(run_id, timeout, |snap| {
        if opts.json {
            println!("{}", serde_json::to_string(&snap)?);
        } else {
            if prev_run_status != Some(snap.status) {
                println!("[run] {} -> {}", snap.run_id, run_status_label(snap.status));
                prev_run_status = Some(snap.status);
            }
            for id in team::ordered_node_ids(&snap) {
                let Some(node) = snap.nodes.get(&id) else {
                    continue;
                };
                if prev_statuses.get(&id) != Some(&node.status) {
                    let extra = if !node.progress.activity.is_empty() {
                        format!(" — {}", node.progress.activity)
                    } else if let Some(ask) = &node.ask {
                        format!(" — ASK: {ask}")
                    } else {
                        String::new()
                    };
                    println!(
                        "  {:<22} {:<10} ({}){}",
                        id,
                        node.status.label(),
                        node.harness,
                        extra
                    );
                    prev_statuses.insert(id, node.status);
                }
            }
        }
        let done = is_run_terminal(snap.status);
        if done {
            final_status = Some(snap.status);
        }
        Ok(done)
    })?;

    if !finished {
        return Ok(124);
    }
    Ok(if final_status == Some(RunStatus::Completed) {
        0
    } else {
        1
    })
}

pub fn cmd_runs_stop(opts: &RuntimeOpts, run_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.stop_run(run_id, None)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        println!(
            "stop requested for run '{}' (status: {})",
            state.run_id,
            run_status_label(state.status)
        );
    }
    Ok(())
}

pub fn cmd_runs_actions(opts: &RuntimeOpts, run_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let actions = client.list_actions(run_id)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&actions)?);
        return Ok(());
    }
    if actions.is_empty() {
        println!("(no orchestration actions)");
        return Ok(());
    }
    println!(
        "{:<10} {:<10} {:<20} {:<18} REASON",
        "ACTION", "STATUS", "REQUESTED BY", "KIND"
    );
    for action in actions {
        let kind = action
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let status = action
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let requested_by = action
            .get("requested_by")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let reason = action
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        println!(
            "{:<10} {:<10} {:<20} {:<18} {}",
            action.get("id").and_then(|v| v.as_str()).unwrap_or("?"),
            status,
            requested_by,
            kind,
            reason
        );
        if kind == "spawn-batch" {
            print_spawn_batch_action_details(&action);
        }
        if kind == "failover" {
            print_failover_action_details(&action);
        }
        let held = json_string_list(&action, "held_downstream");
        if !held.is_empty() {
            println!("  holds downstream: {}", held.join(", "));
        }
    }
    Ok(())
}

fn json_string_list(value: &serde_json::Value, key: &str) -> Vec<String> {
    value
        .get(key)
        .and_then(|v| v.as_array())
        .map(|xs| {
            xs.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn print_failover_action_details(action: &serde_json::Value) {
    if let Some(node) = action.get("node").and_then(|v| v.as_str()) {
        println!("  node: {node}");
    }
    if let Some(failure) = action.get("failure") {
        let class = failure
            .get("class")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let summary = failure
            .get("summary")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        println!("  failure: {class} — {summary}");
        if let Some(retry_after) = failure.get("retry_after").and_then(|v| v.as_u64()) {
            println!("  retry-after: {retry_after}");
        }
    }
    let candidates = json_string_list(action, "candidates");
    if !candidates.is_empty() {
        println!("  candidates: {}", candidates.join(", "));
    }
    if action
        .get("same_pair_retry")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        println!("  same-pair retry: available (--resolution retry_same_pair)");
    }
    if let (Some(handoffs), Some(max_handoffs)) = (
        action.get("handoffs").and_then(|v| v.as_u64()),
        action.get("max_handoffs").and_then(|v| v.as_u64()),
    ) {
        println!("  handoffs: {handoffs}/{max_handoffs}");
    }
}

fn print_spawn_batch_action_details(action: &serde_json::Value) {
    let Some(tasks) = action.get("tasks").and_then(|v| v.as_array()) else {
        return;
    };
    println!("  proposed nodes: {}", tasks.len());
    for task in tasks {
        let id = task
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("<missing id>");
        let mut attrs = Vec::new();
        for key in ["harness", "husky", "model"] {
            if let Some(value) = task
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
            {
                attrs.push(format!("{key}={value}"));
            }
        }
        let deps = json_string_list(task, "depends_on");
        let deps = if deps.is_empty() {
            "independent".to_string()
        } else {
            format!("depends_on={}", deps.join(","))
        };
        let reviews = task
            .get("reviews")
            .and_then(|v| v.as_str())
            .map(|target| format!(" reviews={target}"))
            .unwrap_or_default();
        let attrs = if attrs.is_empty() {
            String::new()
        } else {
            format!(" ({})", attrs.join(" "))
        };
        println!("    {id}{attrs}: {deps}{reviews}");
    }
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_runs_action_decision(
    opts: &RuntimeOpts,
    run_id: &str,
    action_id: &str,
    approve: bool,
    resolution: Option<&str>,
    note: Option<&str>,
    reason: Option<&str>,
    candidate: Option<&str>,
) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let mut body = serde_json::Map::new();
    if let Some(v) = resolution {
        body.insert("resolution".into(), json!(v));
    }
    if let Some(v) = note {
        body.insert("note".into(), json!(v));
    }
    if let Some(v) = reason {
        body.insert("reason".into(), json!(v));
    }
    if let Some(v) = candidate {
        body.insert("candidate".into(), json!(v));
    }
    let decision = if approve { "approve" } else { "reject" };
    let response = client.decide_action(
        run_id,
        action_id,
        decision,
        &serde_json::Value::Object(body),
    )?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&response)?);
    } else {
        println!(
            "action '{action_id}' {} in run '{run_id}'",
            if approve { "approved" } else { "rejected" }
        );
        if approve {
            if let Some(node) = response.get("node").and_then(|v| v.as_str()) {
                println!("failover continuation started for node: {node}");
            }
            let mut node_ids = json_string_list(&response, "node_ids");
            if node_ids.is_empty() {
                if let Some(tasks) = response
                    .get("action")
                    .and_then(|action| action.get("tasks"))
                    .and_then(|v| v.as_array())
                {
                    node_ids = tasks
                        .iter()
                        .filter_map(|task| task.get("id")?.as_str().map(str::to_string))
                        .collect();
                }
            }
            if !node_ids.is_empty() {
                println!("spawned nodes: {}", node_ids.join(", "));
            }
        }
        let mut held = json_string_list(&response, "held_downstream");
        if held.is_empty() {
            if let Some(action) = response.get("action") {
                held = json_string_list(action, "held_downstream");
            }
        }
        if approve && !held.is_empty() {
            println!("held downstream nodes: {}", held.join(", "));
        }
    }
    Ok(())
}

fn valid_batch_node_id(id: &str) -> bool {
    !matches!(id, "" | "." | "..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn require_task_string<'a>(
    task: &'a serde_json::Map<String, serde_json::Value>,
    id: &str,
    key: &str,
) -> Result<&'a str> {
    task.get(key)
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| anyhow!("subgraph task '{id}': '{key}' must be a non-empty string"))
}

fn optional_task_string(
    task: &serde_json::Map<String, serde_json::Value>,
    id: &str,
    key: &str,
) -> Result<()> {
    if let Some(value) = task.get(key) {
        if value.as_str().is_none() {
            bail!("subgraph task '{id}': '{key}' must be a string");
        }
    }
    Ok(())
}

fn optional_task_bool(
    task: &serde_json::Map<String, serde_json::Value>,
    id: &str,
    key: &str,
) -> Result<()> {
    if let Some(value) = task.get(key) {
        if !value.is_boolean() {
            bail!("subgraph task '{id}': '{key}' must be a boolean");
        }
    }
    Ok(())
}

fn optional_task_string_list(
    task: &serde_json::Map<String, serde_json::Value>,
    id: &str,
    key: &str,
) -> Result<Vec<String>> {
    let Some(value) = task.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        bail!("subgraph task '{id}': '{key}' must be a list of strings");
    };
    let mut out = Vec::new();
    for item in items {
        let Some(text) = item.as_str().filter(|v| !v.trim().is_empty()) else {
            bail!("subgraph task '{id}': '{key}' must be a list of non-empty strings");
        };
        out.push(text.to_string());
    }
    Ok(out)
}

fn validate_subgraph_batch(value: &serde_json::Value) -> Result<()> {
    let obj = value
        .as_object()
        .ok_or_else(|| anyhow!("subgraph YAML must be a mapping"))?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "reason" | "tasks") {
            bail!("subgraph YAML has unknown top-level field '{key}'");
        }
    }
    if let Some(reason) = obj.get("reason") {
        if !reason.is_string() {
            bail!("subgraph field 'reason' must be a string");
        }
    }
    let tasks = obj
        .get("tasks")
        .and_then(|v| v.as_array())
        .filter(|xs| !xs.is_empty())
        .ok_or_else(|| anyhow!("subgraph YAML requires a non-empty 'tasks' list"))?;

    const ALLOWED_TASK_FIELDS: &[&str] = &[
        "id",
        "husky",
        "harness",
        "model",
        "in",
        "out",
        "depends_on",
        "reviews",
        "optional",
        "permission_mode",
        "skills",
        "team_context",
    ];
    let mut ids = std::collections::HashSet::new();
    let mut internal_edges: Vec<(String, Vec<String>)> = Vec::new();
    for (index, task_value) in tasks.iter().enumerate() {
        let task = task_value
            .as_object()
            .ok_or_else(|| anyhow!("subgraph task #{index} must be a mapping"))?;
        for key in task.keys() {
            if !ALLOWED_TASK_FIELDS.contains(&key.as_str()) {
                bail!("subgraph task #{index} has unsupported field '{key}'");
            }
        }
        let provisional = task
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("<missing id>");
        let id = require_task_string(task, provisional, "id")?;
        if !valid_batch_node_id(id) {
            bail!("subgraph task '{id}': id must use only letters, digits, '-', '_' or '.'");
        }
        if id == "self" {
            bail!("subgraph task id 'self' is reserved for the caller alias; pick another id");
        }
        if !ids.insert(id.to_string()) {
            bail!("subgraph YAML duplicates task id '{id}'");
        }
        require_task_string(task, id, "in")?;
        for key in ["husky", "harness", "model", "out", "reviews"] {
            optional_task_string(task, id, key)?;
        }
        for key in ["optional", "team_context"] {
            optional_task_bool(task, id, key)?;
        }
        let depends_on = optional_task_string_list(task, id, "depends_on")?;
        optional_task_string_list(task, id, "skills")?;
        if let Some(mode) = task.get("permission_mode").and_then(|v| v.as_str()) {
            if !matches!(mode, "bypass" | "accept-edits" | "plan" | "default") {
                bail!("subgraph task '{id}': unknown permission_mode '{mode}'");
            }
        } else if task.contains_key("permission_mode") {
            bail!("subgraph task '{id}': 'permission_mode' must be a string");
        }
        if let Some(reviews) = task.get("reviews").and_then(|v| v.as_str()) {
            if reviews.trim().is_empty() {
                bail!("subgraph task '{id}': 'reviews' must be a non-empty string");
            }
            let covered = depends_on
                .iter()
                .any(|dep| dep == reviews || dep == "self" || reviews == "self");
            if !covered {
                bail!(
                    "subgraph task '{id}': reviews target '{reviews}' must also appear in depends_on"
                );
            }
        }
        internal_edges.push((id.to_string(), depends_on));
    }

    let batch_ids: std::collections::HashSet<&str> =
        internal_edges.iter().map(|(id, _)| id.as_str()).collect();
    let mut visiting = std::collections::HashSet::new();
    let mut done = std::collections::HashSet::new();
    fn visit(
        id: &str,
        edges: &std::collections::BTreeMap<&str, &Vec<String>>,
        batch_ids: &std::collections::HashSet<&str>,
        visiting: &mut std::collections::HashSet<String>,
        done: &mut std::collections::HashSet<String>,
    ) -> Result<()> {
        if done.contains(id) {
            return Ok(());
        }
        if !visiting.insert(id.to_string()) {
            bail!("subgraph YAML contains a dependency cycle through '{id}'");
        }
        if let Some(deps) = edges.get(id) {
            for dep in deps.iter().filter(|dep| batch_ids.contains(dep.as_str())) {
                visit(dep, edges, batch_ids, visiting, done)?;
            }
        }
        visiting.remove(id);
        done.insert(id.to_string());
        Ok(())
    }
    let edges: std::collections::BTreeMap<&str, &Vec<String>> = internal_edges
        .iter()
        .map(|(id, deps)| (id.as_str(), deps))
        .collect();
    for (id, _) in &internal_edges {
        visit(id, &edges, &batch_ids, &mut visiting, &mut done)?;
    }
    Ok(())
}

fn batch_body_from_file(
    path: &Path,
    reason_override: Option<String>,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading subgraph file {}", path.display()))?;
    let yaml: serde_yaml::Value = serde_yaml::from_str(&text)
        .with_context(|| format!("parsing subgraph YAML {}", path.display()))?;
    let json = serde_json::to_value(yaml).context("converting subgraph YAML to JSON")?;
    validate_subgraph_batch(&json)?;
    let mut obj = json
        .as_object()
        .cloned()
        .ok_or_else(|| anyhow!("subgraph YAML must be a mapping"))?;
    if let Some(reason) = reason_override {
        obj.insert("reason".into(), json!(reason));
    }
    Ok(obj)
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_spawn(opts: &RuntimeOpts, args: SpawnArgs) -> Result<()> {
    let run_id = resolve_agent_run_id(args.run_id.as_deref())?;
    let body = if let Some(path) = args.file.as_ref() {
        batch_body_from_file(path, args.reason)?
    } else {
        if args.independent && !args.after.is_empty() {
            bail!("--independent cannot be used together with --after");
        }
        let task = match (args.task, args.task_file) {
            (Some(text), None) => text,
            (None, Some(path)) => std::fs::read_to_string(&path)
                .with_context(|| format!("reading task file {}", path.display()))?,
            _ => bail!("pass exactly one of --task or --task-file"),
        };
        let mut body = serde_json::Map::new();
        for (key, value) in [
            ("id", args.id),
            ("husky", args.husky),
            ("harness", args.harness),
            ("model", args.model),
            ("out", args.out),
            ("reviews", args.reviews),
            ("permission_mode", args.permission_mode),
            ("reason", args.reason),
        ] {
            if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
                body.insert(key.into(), json!(value));
            }
        }
        body.insert("task".into(), json!(task));
        if args.independent {
            body.insert("after".into(), json!(Vec::<String>::new()));
        } else if !args.after.is_empty() {
            body.insert("after".into(), json!(args.after));
        }
        if !args.skills.is_empty() {
            body.insert("skills".into(), json!(args.skills));
        }
        body
    };
    let batch_node_ids = body
        .get("tasks")
        .and_then(|v| v.as_array())
        .map(|tasks| {
            tasks
                .iter()
                .filter_map(|task| task.get("id")?.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let client = RuntimeClient::new(opts);
    let mut response = client.spawn_node(&run_id, &serde_json::Value::Object(body))?;
    if !batch_node_ids.is_empty() && response.get("node_ids").is_none() {
        response["node_ids"] = json!(batch_node_ids);
    }
    if response.get("held_downstream").is_none() {
        if let Some(held) = response
            .get("action")
            .and_then(|action| action.get("held_downstream"))
            .cloned()
        {
            response["held_downstream"] = held;
        }
    }
    print_mutation_response(opts, &response, "spawn")
}

#[derive(Debug, Clone, Default)]
pub struct SpawnArgs {
    pub run_id: Option<String>,
    pub file: Option<PathBuf>,
    pub id: Option<String>,
    pub husky: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub task: Option<String>,
    pub task_file: Option<PathBuf>,
    pub out: Option<String>,
    pub after: Vec<String>,
    pub independent: bool,
    pub reviews: Option<String>,
    pub skills: Vec<String>,
    pub permission_mode: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct VerdictArgs {
    pub run_id: Option<String>,
    pub target: Option<String>,
    pub summary: Option<String>,
    pub findings: Vec<String>,
    pub findings_json: Option<String>,
    pub next_task: Option<String>,
}

fn parse_finding(text: &str) -> crate::state::ReviewFinding {
    let severity_names = ["blocker", "high", "medium", "low", "info"];
    let parts: Vec<&str> = text.splitn(4, ':').collect();
    let (severity, rest) = if parts.len() >= 2 && severity_names.contains(&parts[0]) {
        (parts[0], parts[1..].join(":"))
    } else {
        ("high", text.to_string())
    };
    let severity = match severity {
        "blocker" => crate::state::FindingSeverity::Blocker,
        "medium" => crate::state::FindingSeverity::Medium,
        "low" => crate::state::FindingSeverity::Low,
        "info" => crate::state::FindingSeverity::Info,
        _ => crate::state::FindingSeverity::High,
    };
    let rest_parts: Vec<&str> = rest.splitn(3, ':').collect();
    let (file, line, message) = if rest_parts.len() == 3 && rest_parts[1].parse::<u32>().is_ok() {
        (
            Some(rest_parts[0].to_string()),
            rest_parts[1].parse::<u32>().ok(),
            rest_parts[2].to_string(),
        )
    } else {
        (None, None, rest)
    };
    crate::state::ReviewFinding {
        severity,
        message,
        file,
        line,
    }
}

fn findings_from_args(args: &VerdictArgs) -> Result<Vec<crate::state::ReviewFinding>> {
    let mut findings: Vec<_> = args.findings.iter().map(|s| parse_finding(s)).collect();
    if let Some(source) = &args.findings_json {
        let text = if source == "-" {
            let mut buf = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)
                .context("reading findings JSON from stdin")?;
            buf
        } else if let Some(path) = source.strip_prefix('@') {
            std::fs::read_to_string(path)
                .with_context(|| format!("reading findings JSON {path}"))?
        } else {
            source.clone()
        };
        let mut extra: Vec<crate::state::ReviewFinding> = serde_json::from_str(&text)
            .context("parsing --findings-json as an array of findings")?;
        findings.append(&mut extra);
    }
    Ok(findings)
}

pub fn cmd_verdict(opts: &RuntimeOpts, verdict: &str, args: VerdictArgs) -> Result<()> {
    let run_id = resolve_agent_run_id(args.run_id.as_deref())?;
    let findings = findings_from_args(&args)?;
    let mut body = serde_json::Map::new();
    body.insert("verdict".into(), json!(verdict));
    if let Some(target) = args.target.filter(|v| !v.trim().is_empty()) {
        body.insert("target".into(), json!(target));
    }
    if let Some(summary) = args.summary.filter(|v| !v.trim().is_empty()) {
        body.insert("summary".into(), json!(summary));
    }
    if !findings.is_empty() {
        body.insert("findings".into(), serde_json::to_value(findings)?);
    }
    if let Some(next) = args.next_task.filter(|v| !v.trim().is_empty()) {
        body.insert("next_task".into(), json!(next));
    }
    let client = RuntimeClient::new(opts);
    let response = client.submit_verdict(&run_id, &serde_json::Value::Object(body))?;
    print_mutation_response(opts, &response, "verdict")
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_feedback(
    opts: &RuntimeOpts,
    target: &str,
    message: &str,
    verdict: &str,
    severity: &str,
    file: Option<&str>,
    line: Option<u32>,
    mut args: VerdictArgs,
) -> Result<()> {
    let severity = match severity {
        "blocker" => crate::state::FindingSeverity::Blocker,
        "medium" => crate::state::FindingSeverity::Medium,
        "low" => crate::state::FindingSeverity::Low,
        "info" => crate::state::FindingSeverity::Info,
        _ => crate::state::FindingSeverity::High,
    };
    let primary = crate::state::ReviewFinding {
        severity,
        message: message.to_string(),
        file: file.map(str::to_string),
        line,
    };
    let mut findings = vec![primary];
    findings.extend(findings_from_args(&args)?);
    // Serialise the already parsed findings through the JSON path so the
    // shorthand and the canonical verdict command share one request shape.
    args.findings.clear();
    args.findings_json = Some(serde_json::to_string(&findings)?);
    args.target = Some(target.to_string());
    if args.summary.is_none() {
        args.summary = Some(message.to_string());
    }
    cmd_verdict(opts, verdict, args)
}

fn print_mutation_response(
    opts: &RuntimeOpts,
    response: &serde_json::Value,
    noun: &str,
) -> Result<()> {
    if opts.json {
        println!("{}", serde_json::to_string_pretty(response)?);
        return Ok(());
    }
    let status = response
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("ok");
    let node_ids = json_string_list(response, "node_ids");
    let held = json_string_list(response, "held_downstream");
    match status {
        "pending_approval" => {
            let action = response
                .get("action_id")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            if !node_ids.is_empty() {
                println!("proposed nodes: {}", node_ids.join(", "));
            }
            println!(
                "{noun} recorded as {action}; awaiting operator approval (do not retry in a loop)"
            );
        }
        "iteration_spawned" => {
            let nodes = response
                .get("spawned_nodes")
                .and_then(|v| v.as_array())
                .map(|xs| {
                    xs.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            println!("feedback iteration spawned: {nodes}");
        }
        "escalated" => {
            let action = response
                .get("action_id")
                .and_then(|v| v.as_str())
                .unwrap_or("?");
            let reason = response
                .get("reason")
                .and_then(|v| v.as_str())
                .unwrap_or("orchestration escalation");
            println!("{noun} escalated as {action}: {reason}");
        }
        other => {
            if !node_ids.is_empty() {
                println!("spawned nodes: {}", node_ids.join(", "));
            } else if let Some(node) = response.get("node_id").and_then(|v| v.as_str()) {
                println!("spawned node: {node}");
            } else {
                println!("{noun}: {other}");
            }
        }
    }
    if !held.is_empty() {
        println!("held downstream nodes: {}", held.join(", "));
    }
    Ok(())
}

pub fn cmd_wait(
    opts: &RuntimeOpts,
    run_id: &str,
    node: Option<&str>,
    timeout_secs: Option<u64>,
) -> Result<i32> {
    let client = RuntimeClient::new(opts);
    // Check current state first (supports disk fallback for already-finished runs).
    if client.endpoint().is_none() {
        let state = client.get_run(run_id)?;
        return finish_wait_result(opts, &state, node);
    }
    let timeout = timeout_secs.map(Duration::from_secs);
    let mut final_state: Option<RunState> = None;
    let settled = client.stream_events(run_id, timeout, |snap| {
        let done = match node {
            Some(target) => match snap.nodes.get(target) {
                Some(n) => n.status.is_terminal(),
                None => bail!("no node '{target}' in run '{run_id}'"),
            },
            None => is_run_terminal(snap.status),
        };
        if done {
            final_state = Some(snap);
            Ok(true)
        } else {
            Ok(false)
        }
    })?;

    if !settled {
        if opts.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "run_id": run_id,
                    "node": node,
                    "timed_out": true,
                }))?
            );
        } else {
            eprintln!("timed out waiting for '{run_id}'");
        }
        return Ok(124);
    }
    let state = final_state.expect("settled wait captured state");
    finish_wait_result(opts, &state, node)
}

fn finish_wait_result(opts: &RuntimeOpts, state: &RunState, node: Option<&str>) -> Result<i32> {
    match node {
        Some(target) => {
            let n = state
                .nodes
                .get(target)
                .ok_or_else(|| anyhow!("no node '{target}' in run '{}'", state.run_id))?;
            if opts.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "run_id": state.run_id,
                        "node": target,
                        "status": n.status.label(),
                        "exit_code": n.exit_code,
                        "output": n.output,
                    }))?
                );
            } else {
                println!(
                    "node '{}' settled with status: {}",
                    target,
                    n.status.label()
                );
            }
            Ok(if n.status == TaskStatus::Done { 0 } else { 1 })
        }
        None => {
            if opts.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "run_id": state.run_id,
                        "status": run_status_label(state.status),
                    }))?
                );
            } else {
                println!(
                    "run '{}' settled with status: {}",
                    state.run_id,
                    run_status_label(state.status)
                );
            }
            Ok(if state.status == RunStatus::Completed {
                0
            } else {
                1
            })
        }
    }
}

pub fn cmd_node_list(opts: &RuntimeOpts, run_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.get_run(run_id)?;
    let flow = client.get_flow(run_id, &state);
    let roster = team::build_team_roster(&state, flow.as_ref(), None);
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&roster)?);
        return Ok(());
    }
    print_nodes_table(&state);
    Ok(())
}

pub fn cmd_node_inspect(opts: &RuntimeOpts, run_id: &str, node_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.get_run(run_id)?;
    let flow = client.get_flow(run_id, &state);
    let node = state
        .nodes
        .get(node_id)
        .ok_or_else(|| anyhow!("no node '{node_id}' in run '{run_id}'"))?;
    let task = flow
        .as_ref()
        .and_then(|f| f.tasks.iter().find(|t| t.id == node_id));
    let payload = json!({
        "run_id": state.run_id,
        "node": node,
        "task": task,
    });
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    println!("node: {}  (run: {})", node.id, state.run_id);
    println!("status: {}", node.status.label());
    println!(
        "harness: {}{}",
        node.harness,
        node.model
            .as_deref()
            .map(|m| format!(" ({m})"))
            .unwrap_or_default()
    );
    if let Some(husky) = task.and_then(|t| t.husky.as_deref()) {
        println!("husky: {husky}");
    }
    if !node.depends_on.is_empty() {
        println!("depends_on: {}", node.depends_on.join(", "));
    }
    if let Some(code) = node.exit_code {
        println!("exit_code: {code}");
    }
    if let Some(ask) = &node.ask {
        println!("pending_ask: {ask}");
    }
    if !node.progress.activity.is_empty() {
        println!("activity: {}", node.progress.activity);
    }
    if !node.output.trim().is_empty() {
        println!("\n--- output ---\n{}", node.output.trim_end());
    }
    if !node.stderr.trim().is_empty() {
        println!("\n--- stderr ---\n{}", node.stderr.trim_end());
    }
    Ok(())
}

pub fn cmd_node_output(opts: &RuntimeOpts, run_id: &str, node_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.get_run(run_id)?;
    let node = state
        .nodes
        .get(node_id)
        .ok_or_else(|| anyhow!("no node '{node_id}' in run '{run_id}'"))?;
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "run_id": state.run_id,
                "node": node.id,
                "status": node.status.label(),
                "output": node.output,
            }))?
        );
        return Ok(());
    }
    print!("{}", node.output);
    if !node.output.is_empty() && !node.output.ends_with('\n') {
        println!();
    }
    Ok(())
}

pub fn cmd_node_logs(opts: &RuntimeOpts, run_id: &str, node_id: &str, stderr: bool) -> Result<()> {
    let client = RuntimeClient::new(opts);
    if !stderr && client.endpoint().is_some() {
        if let Ok(tr) = client.get_transcript(run_id, node_id) {
            if opts.json {
                println!("{}", serde_json::to_string_pretty(&tr)?);
                return Ok(());
            }
            if let Some(turns) = tr.get("turns").and_then(|v| v.as_array()) {
                for t in turns {
                    let role = t.get("role").and_then(|v| v.as_str()).unwrap_or("?");
                    let text = t.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    println!("[{role}]\n{}\n", text.trim_end());
                }
                return Ok(());
            }
        }
    }
    let state = client.get_run(run_id)?;
    let node = state
        .nodes
        .get(node_id)
        .ok_or_else(|| anyhow!("no node '{node_id}' in run '{run_id}'"))?;
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "run_id": state.run_id,
                "node": node.id,
                "status": node.status.label(),
                "turns": node.turns,
                "stderr": node.stderr,
                "output": node.output,
            }))?
        );
        return Ok(());
    }
    if stderr {
        print!("{}", node.stderr);
        if !node.stderr.is_empty() && !node.stderr.ends_with('\n') {
            println!();
        }
    } else if !node.turns.is_empty() {
        for t in &node.turns {
            println!("[{:?}]\n{}\n", t.role, t.text.trim_end());
        }
    } else {
        print!("{}", node.output);
        if !node.output.is_empty() && !node.output.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

pub fn cmd_node_stop(opts: &RuntimeOpts, run_id: &str, node_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.stop_run(run_id, Some(node_id))?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        let status = state
            .nodes
            .get(node_id)
            .map(|n| n.status.label())
            .unwrap_or("unknown");
        println!("stop requested for node '{node_id}' (status: {status})");
    }
    Ok(())
}

pub fn cmd_node_steer(
    opts: &RuntimeOpts,
    run_id: &str,
    node_id: &str,
    message: &str,
) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.steer_node(run_id, node_id, message)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        println!("steered node '{node_id}' in run '{run_id}'");
    }
    Ok(())
}

pub fn cmd_node_rerun(opts: &RuntimeOpts, run_id: &str, node_id: &str) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.rerun_node(run_id, node_id)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        println!("rerun queued for node '{node_id}' in run '{run_id}'");
    }
    Ok(())
}

pub fn cmd_node_unblock(
    opts: &RuntimeOpts,
    run_id: &str,
    node_id: &str,
    without: &[String],
) -> Result<()> {
    if without.is_empty() {
        bail!("provide at least one --without <dependency>");
    }
    let client = RuntimeClient::new(opts);
    let state = client.unblock_node(run_id, node_id, without)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        println!(
            "node '{node_id}' in run '{run_id}' will run without: {}",
            without.join(", ")
        );
    }
    Ok(())
}

pub fn cmd_node_answer(
    opts: &RuntimeOpts,
    run_id: &str,
    node_id: &str,
    text: &str,
    question_id: Option<usize>,
) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let state = client.answer_node(run_id, node_id, text, question_id)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&state)?);
    } else {
        println!("answered node '{node_id}' in run '{run_id}'");
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct NodeAddArgs {
    pub run_id: String,
    pub id: Option<String>,
    pub husky: Option<String>,
    pub harness: Option<String>,
    pub model: Option<String>,
    pub after: Vec<String>,
    pub skills: Vec<String>,
    pub prompt: String,
    pub out: Option<String>,
}

pub fn cmd_node_add(opts: &RuntimeOpts, args: NodeAddArgs) -> Result<()> {
    if args.husky.is_none() && args.harness.is_none() {
        bail!("provide either --husky <name> or --harness <id>");
    }
    let client = RuntimeClient::new(opts);
    let current = client.get_run(&args.run_id)?;
    let node_id = match args.id {
        Some(id) => id,
        None => {
            let base = args
                .husky
                .as_deref()
                .or(args.harness.as_deref())
                .unwrap_or("node");
            unique_node_id(&current, base)
        }
    };

    let mut task_obj = serde_json::Map::new();
    task_obj.insert("id".into(), json!(node_id));
    task_obj.insert("in".into(), json!(args.prompt));
    if let Some(h) = &args.harness {
        task_obj.insert("harness".into(), json!(h));
    }
    if let Some(husky) = &args.husky {
        task_obj.insert("husky".into(), json!(husky));
    }
    if let Some(model) = &args.model {
        task_obj.insert("model".into(), json!(model));
    }
    if !args.after.is_empty() {
        task_obj.insert("depends_on".into(), json!(args.after));
    }
    if !args.skills.is_empty() {
        task_obj.insert("skills".into(), json!(args.skills));
    }
    if let Some(out) = &args.out {
        task_obj.insert("out".into(), json!(out));
    }

    let patch = json!({ "add": [serde_json::Value::Object(task_obj)] });
    let updated = client.patch_graph(&args.run_id, &patch)?;
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "run_id": updated.run_id,
                "added": node_id,
                "state": updated,
            }))?
        );
    } else {
        println!("added node '{node_id}' to run '{}'", updated.run_id);
    }
    Ok(())
}

// --------------------------------------------------------------------------
// Agent-inside-node commands
// --------------------------------------------------------------------------

fn resolve_agent_run_id(explicit: Option<&str>) -> Result<String> {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| non_empty_env(ENV_RUN_ID))
        .ok_or_else(|| {
            anyhow!(
                "no run id specified (pass --run <id> or run inside a zori node with {ENV_RUN_ID})"
            )
        })
}

fn resolve_agent_node_id(explicit: Option<&str>) -> Result<String> {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| non_empty_env(ENV_NODE_ID))
        .ok_or_else(|| {
            anyhow!("no node id specified (pass --node <id> or run inside a zori node with {ENV_NODE_ID})")
        })
}

pub fn cmd_whoami(opts: &RuntimeOpts, run_id: Option<&str>, node_id: Option<&str>) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    let node_id = resolve_agent_node_id(node_id)?;
    let client = RuntimeClient::new(opts);
    let state = client.get_run(&run_id)?;
    let flow = client.get_flow(&run_id, &state);
    let node = state
        .nodes
        .get(&node_id)
        .ok_or_else(|| anyhow!("no node '{node_id}' in run '{run_id}'"))?;
    let task: Option<&Task> = flow
        .as_ref()
        .and_then(|f| f.tasks.iter().find(|t| t.id == node_id));
    let auth_claims = client.agent_whoami();
    let payload = json!({
        "run_id": state.run_id,
        "flow_name": state.flow_name,
        "node": node.id,
        "status": node.status.label(),
        "harness": node.harness,
        "model": node.model,
        "role": task.and_then(|t| t.husky.clone()),
        "depends_on": node.depends_on,
        "skills": task.zip(flow.as_ref()).map(|(t, f)| crate::skills::effective(f, t)).unwrap_or_default(),
        "run_dir": non_empty_env("ZORI_RUN_DIR").or_else(|| state.out_dir.as_ref().map(|p| p.display().to_string())),
        "task_dir": non_empty_env("ZORI_TASK_DIR"),
        "work_dir": non_empty_env("ZORI_TASK_WORK"),
        "project_dir": non_empty_env("ZORI_PROJECT_DIR"),
        "endpoint": client.endpoint(),
        "auth": auth_claims,
    });
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    println!("run:     {} ({})", state.run_id, state.flow_name);
    println!("node:    {}", node.id);
    println!("status:  {}", node.status.label());
    println!(
        "harness: {}{}",
        node.harness,
        node.model
            .as_deref()
            .map(|m| format!(" ({m})"))
            .unwrap_or_default()
    );
    if let Some(role) = task.and_then(|t| t.husky.as_deref()) {
        println!("role:    {role}");
    }
    if !node.depends_on.is_empty() {
        println!("deps:    {}", node.depends_on.join(", "));
    }
    if let Some(ep) = client.endpoint() {
        println!("server:  {ep}");
    }
    Ok(())
}

pub fn cmd_team(opts: &RuntimeOpts, run_id: Option<&str>, node_id: Option<&str>) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    let self_node = node_id
        .map(str::to_string)
        .or_else(|| non_empty_env(ENV_NODE_ID));
    let client = RuntimeClient::new(opts);
    let state = client.get_run(&run_id)?;
    let flow = client.get_flow(&run_id, &state);
    let members: Vec<TeamMember> =
        team::build_team_roster(&state, flow.as_ref(), self_node.as_deref());
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "run_id": state.run_id,
                "flow_name": state.flow_name,
                "status": run_status_label(state.status),
                "members": members,
            }))?
        );
        return Ok(());
    }
    println!(
        "team for {} ({}, status: {}):",
        state.run_id,
        state.flow_name,
        run_status_label(state.status)
    );
    for m in &members {
        let marker = if m.is_self { "*" } else { " " };
        let role = m
            .role
            .as_deref()
            .map(|r| format!(" [{r}]"))
            .unwrap_or_default();
        let summary = m
            .summary
            .as_deref()
            .map(|s| format!(" — {s}"))
            .unwrap_or_default();
        println!(
            "{marker} {:<20} {:<9} {:<10}{}{}",
            m.node, m.status, m.harness, role, summary
        );
    }
    Ok(())
}

pub fn cmd_context(opts: &RuntimeOpts, run_id: Option<&str>, node_id: Option<&str>) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    let node_id = resolve_agent_node_id(node_id)?;
    let client = RuntimeClient::new(opts);
    let state = client.get_run(&run_id)?;
    let mut live_ctx = None;
    if client.endpoint().is_some() {
        match client.get_team_context(&run_id, &node_id) {
            Ok(ctx) => live_ctx = Some(ctx),
            Err(e) if client.explicit_endpoint_error(&e) => return Err(e),
            Err(_) => {}
        }
    }
    let ctx: TeamContext = match live_ctx {
        Some(ctx) => ctx,
        None => {
            let mut flow = client.get_flow(&run_id, &state).unwrap_or_else(|| Flow {
                name: state.flow_name.clone(),
                mode: crate::config::FlowMode::Pipeline,
                crew: None,
                cwd: None,
                permission_mode: None,
                default_timeout_secs: None,
                max_parallel: None,
                inputs: BTreeMap::new(),
                harnesses: BTreeMap::new(),
                watchdog: None,
                failover: None,
                skills: Vec::new(),
                skills_dirs: Vec::new(),
                team_context: None,
                orchestration: None,
                tasks: Vec::new(),
            });
            if let Some(inputs) = manifest_inputs_from_disk(&state) {
                flow = team::with_runtime_inputs(&flow, &inputs);
            }
            team::build_team_context_with_control(&state, &flow, &node_id, None, false)
                .ok_or_else(|| anyhow!("no node '{node_id}' in run '{run_id}'"))?
        }
    };
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&ctx)?);
    } else {
        print!("{}", ctx.to_markdown());
    }
    Ok(())
}

pub fn cmd_fleet(opts: &RuntimeOpts) -> Result<()> {
    let client = RuntimeClient::new(opts);
    let fleet = client.get_fleet()?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&fleet)?);
        return Ok(());
    }
    let models: Vec<FleetEntry> = fleet
        .get("models")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let personal: Vec<Husky> = fleet
        .get("huskies")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let builtins: Vec<Husky> = fleet
        .get("builtin_huskies")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let mut huskies = builtins;
    for h in personal {
        if let Some(pos) = huskies.iter().position(|b| b.name == h.name) {
            huskies[pos] = h;
        } else {
            huskies.push(h);
        }
    }
    println!("Fleet models ({}):", models.len());
    for m in &models {
        println!("  {:<12} {}", m.harness, m.model);
    }
    println!("\nHuskies ({}):", huskies.len());
    for h in &huskies {
        let target = match (&h.harness, &h.model) {
            (Some(hr), Some(m)) => format!("{hr}/{m}"),
            (Some(hr), None) => hr.clone(),
            _ => "-".into(),
        };
        let desc = h.description.as_deref().unwrap_or("");
        println!("  {:<16} {:<24} {desc}", h.name, target);
    }
    Ok(())
}

pub fn cmd_agent_output(opts: &RuntimeOpts, node_id: &str, run_id: Option<&str>) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    cmd_node_output(opts, &run_id, node_id)
}

pub fn cmd_message(opts: &RuntimeOpts, to: &str, text: &str, run_id: Option<&str>) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    let client = RuntimeClient::new(opts);
    let msg = client.send_message(&run_id, to, text)?;
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "message": msg }))?
        );
    } else {
        println!("sent {} to {} (from {})", msg.id, msg.to, msg.from);
    }
    Ok(())
}

pub fn cmd_messages(
    opts: &RuntimeOpts,
    unread: bool,
    all: bool,
    mark_read: bool,
    run_id: Option<&str>,
    node_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    let to = if all {
        None
    } else {
        node_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| non_empty_env(ENV_NODE_ID))
    };
    let client = RuntimeClient::new(opts);
    let messages = client.list_messages(&run_id, to.as_deref(), unread, all, mark_read)?;
    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "messages": messages }))?
        );
        return Ok(());
    }
    if messages.is_empty() {
        println!("no messages");
        return Ok(());
    }
    for m in &messages {
        let status = if m.read_at.is_some() {
            "read"
        } else {
            "unread"
        };
        println!("[{}] {} -> {} ({}): {}", m.id, m.from, m.to, status, m.body);
    }
    Ok(())
}

// --------------------------------------------------------------------------
// Zori Crew CLI (`zori crew ...`, §4.4)
// --------------------------------------------------------------------------

fn url_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                use std::fmt::Write as _;
                let _ = write!(out, "%{b:02X}");
            }
        }
    }
    out
}

pub fn cmd_crew_publish(
    opts: &RuntimeOpts,
    file: &Path,
    name: Option<&str>,
    kind: Option<&str>,
    description: Option<&str>,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let data =
        std::fs::read(file).with_context(|| format!("reading artifact file {}", file.display()))?;
    let artifact_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| file.file_name().map(|s| s.to_string_lossy().into_owned()))
        .ok_or_else(|| anyhow!("cannot determine artifact name from {}", file.display()))?;
    let mut qs = format!("name={}", url_encode_query(&artifact_name));
    if let Some(k) = kind.map(str::trim).filter(|s| !s.is_empty()) {
        qs.push_str(&format!("&kind={}", url_encode_query(k)));
    }
    if let Some(d) = description.map(str::trim).filter(|s| !s.is_empty()) {
        qs.push_str(&format!("&description={}", url_encode_query(d)));
    }
    let client = RuntimeClient::new(opts);
    let resp = client.post_bytes(&format!("/api/runs/{run_id}/crew/publish?{qs}"), &data)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else if let Some(art) = resp.get("artifact") {
        let id = art.get("id").and_then(|v| v.as_str()).unwrap_or("-");
        let fname = art
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&artifact_name);
        let bytes = art.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0);
        println!("published {id} ({fname}, {bytes} B)");
    } else {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_crew_say(
    opts: &RuntimeOpts,
    to: Vec<String>,
    kind: &str,
    artifacts: Vec<String>,
    text: &str,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let mut artifact_ids = Vec::new();
    for item in artifacts {
        let path = Path::new(&item);
        if path.is_file() {
            let data = std::fs::read(path)
                .with_context(|| format!("reading artifact file {}", path.display()))?;
            let fname = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .ok_or_else(|| anyhow!("invalid artifact file path '{}'", path.display()))?;
            let qs = format!("name={}&kind=document", url_encode_query(&fname));
            let resp =
                client.post_bytes(&format!("/api/runs/{run_id}/crew/publish?{qs}"), &data)?;
            let aid = resp
                .get("artifact")
                .and_then(|a| a.get("id"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("server did not return artifact id for '{fname}'"))?;
            artifact_ids.push(aid.to_string());
        } else if item.starts_with("art-") {
            artifact_ids.push(item);
        } else {
            bail!("artifact file not found: {item}");
        }
    }
    let body = json!({
        "to": to,
        "kind": kind,
        "body": text,
        "artifacts": artifact_ids,
    });
    let resp: serde_json::Value =
        client.post_json(&format!("/api/runs/{run_id}/crew/say"), &body)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        let msg_id = resp
            .get("message")
            .and_then(|m| m.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        let hops_used = resp
            .get("chain_hops_used")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let hops_limit = resp
            .get("chain_hops_limit")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        println!("sent {kind} {msg_id} (hops: {hops_used}/{hops_limit})");
    }
    Ok(())
}

pub fn cmd_crew_members(opts: &RuntimeOpts, run_id: Option<&str>) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let val = if client.endpoint().is_some() {
        match client.get_json::<serde_json::Value>(&format!("/api/runs/{run_id}/crew/state")) {
            Ok(v) => v,
            Err(e) if client.explicit_endpoint_error(&e) => return Err(e),
            Err(_) => offline_crew_state(&opts.runs_root(), &run_id)?,
        }
    } else {
        offline_crew_state(&opts.runs_root(), &run_id)?
    };
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&val)?);
        return Ok(());
    }
    println!(
        "{:<18} {:<10} {:<16} {:<6} ROLE",
        "MEMBER", "STATUS", "HARNESS", "QUEUE"
    );
    if let Some(members) = val.get("members").and_then(|m| m.as_array()) {
        for m in members {
            let id = m.get("id").and_then(|v| v.as_str()).unwrap_or("-");
            let st = m.get("status").and_then(|v| v.as_str()).unwrap_or("-");
            let harness = m.get("harness").and_then(|v| v.as_str()).unwrap_or("-");
            let model = m
                .get("model")
                .and_then(|v| v.as_str())
                .map(|s| format!("/{s}"))
                .unwrap_or_default();
            let qlen = m.get("queue_len").and_then(|v| v.as_u64()).unwrap_or(0);
            let role = m.get("role").and_then(|v| v.as_str()).unwrap_or("");
            println!(
                "@{:<17} {:<10} {:<16} {:<6} {role}",
                id,
                st,
                format!("{harness}{model}"),
                qlen
            );
        }
    }
    Ok(())
}

pub fn cmd_crew_history(
    opts: &RuntimeOpts,
    limit: usize,
    member: Option<&str>,
    chain_id: Option<&str>,
    after_seq: u64,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let mut qs = format!("after_seq={after_seq}&limit={limit}");
    if let Some(m) = member {
        qs.push_str(&format!("&member={}", url_encode_query(m)));
    }
    if let Some(c) = chain_id {
        qs.push_str(&format!("&chain_id={}", url_encode_query(c)));
    }
    let val = if client.endpoint().is_some() {
        match client
            .get_json::<serde_json::Value>(&format!("/api/runs/{run_id}/crew/messages?{qs}"))
        {
            Ok(v) => v,
            Err(e) if client.explicit_endpoint_error(&e) => return Err(e),
            Err(_) => offline_crew_messages(
                &opts.runs_root(),
                &run_id,
                after_seq,
                limit,
                member,
                chain_id,
            )?,
        }
    } else {
        offline_crew_messages(
            &opts.runs_root(),
            &run_id,
            after_seq,
            limit,
            member,
            chain_id,
        )?
    };
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&val)?);
        return Ok(());
    }
    let msgs = val
        .get("messages")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if msgs.is_empty() {
        println!("no messages");
        return Ok(());
    }
    for m in msgs {
        let id = m.get("id").and_then(|v| v.as_str()).unwrap_or("-");
        let author = m.get("author").and_then(|v| v.as_str()).unwrap_or("-");
        let kind = m.get("kind").and_then(|v| v.as_str()).unwrap_or("-");
        let body = m.get("body").and_then(|v| v.as_str()).unwrap_or("");
        let to: Vec<&str> = m
            .get("to")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let to_s = if to.is_empty() {
            String::new()
        } else {
            format!(" -> {}", to.join(","))
        };
        let arts: Vec<&str> = m
            .get("artifacts")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let art_s = if arts.is_empty() {
            String::new()
        } else {
            format!(" [artifacts: {}]", arts.join(", "))
        };
        println!("[{id}] {author} ({kind}{to_s}): {body}{art_s}");
    }
    Ok(())
}

pub fn cmd_crew_artifacts(
    opts: &RuntimeOpts,
    member: Option<&str>,
    invocation: Option<&str>,
    chain_id: Option<&str>,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let mut parts = Vec::new();
    if let Some(m) = member {
        parts.push(format!("member={}", url_encode_query(m)));
    }
    if let Some(i) = invocation {
        parts.push(format!("invocation={}", url_encode_query(i)));
    }
    if let Some(c) = chain_id {
        parts.push(format!("chain_id={}", url_encode_query(c)));
    }
    let path = if parts.is_empty() {
        format!("/api/runs/{run_id}/crew/artifacts")
    } else {
        format!("/api/runs/{run_id}/crew/artifacts?{}", parts.join("&"))
    };
    let val = if client.endpoint().is_some() {
        match client.get_json::<serde_json::Value>(&path) {
            Ok(v) => v,
            Err(e) if client.explicit_endpoint_error(&e) => return Err(e),
            Err(_) => {
                offline_crew_artifacts(&opts.runs_root(), &run_id, member, invocation, chain_id)?
            }
        }
    } else {
        offline_crew_artifacts(&opts.runs_root(), &run_id, member, invocation, chain_id)?
    };
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&val)?);
        return Ok(());
    }
    let arts = val
        .get("artifacts")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    if arts.is_empty() {
        println!("no artifacts");
        return Ok(());
    }
    println!(
        "{:<10} {:<16} {:<10} {:<10} NAME",
        "ID", "MEMBER", "KIND", "BYTES"
    );
    for a in arts {
        let id = a.get("id").and_then(|v| v.as_str()).unwrap_or("-");
        let mem = a.get("member").and_then(|v| v.as_str()).unwrap_or("-");
        let kind = a.get("kind").and_then(|v| v.as_str()).unwrap_or("-");
        let bytes = a.get("bytes").and_then(|v| v.as_u64()).unwrap_or(0);
        let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("-");
        println!("{:<10} @{:<15} {:<10} {:<10} {name}", id, mem, kind, bytes);
    }
    Ok(())
}

pub fn cmd_crew_artifact(
    opts: &RuntimeOpts,
    artifact_id: &str,
    out: Option<&Path>,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    validate_path_segment("artifact id", artifact_id)?;
    let client = RuntimeClient::new(opts);
    let bytes = if client.endpoint().is_some() {
        match client.get_bytes(&format!("/api/runs/{run_id}/crew/artifacts/{artifact_id}")) {
            Ok(b) => b,
            Err(e) if client.explicit_endpoint_error(&e) => return Err(e),
            Err(_) => offline_crew_artifact_bytes(&opts.runs_root(), &run_id, artifact_id)?,
        }
    } else {
        offline_crew_artifact_bytes(&opts.runs_root(), &run_id, artifact_id)?
    };
    if let Some(dest) = out {
        std::fs::write(dest, &bytes)
            .with_context(|| format!("writing artifact to {}", dest.display()))?;
        if opts.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "artifact_id": artifact_id,
                    "out": dest.display().to_string(),
                    "bytes": bytes.len(),
                }))?
            );
        } else {
            println!(
                "saved {artifact_id} ({} B) to {}",
                bytes.len(),
                dest.display()
            );
        }
    } else if opts.json {
        let text = String::from_utf8_lossy(&bytes);
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "artifact_id": artifact_id,
                "bytes": bytes.len(),
                "content": text,
            }))?
        );
    } else {
        use std::io::Write as _;
        std::io::stdout().write_all(&bytes)?;
    }
    Ok(())
}

pub fn cmd_crew_send(
    opts: &RuntimeOpts,
    to: Vec<String>,
    reply_to: Option<&str>,
    new_session: bool,
    text: &str,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let body = json!({
        "to": to,
        "body": text,
        "reply_to": reply_to,
        "new_session": new_session,
    });
    let resp: serde_json::Value =
        client.post_json(&format!("/api/runs/{run_id}/crew/messages"), &body)?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        let msg_id = resp
            .get("message")
            .and_then(|m| m.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        let chain_id = resp
            .get("chain")
            .and_then(|c| c.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("-");
        println!("sent {msg_id} (chain: {chain_id})");
    }
    Ok(())
}

pub fn cmd_crew_pause(opts: &RuntimeOpts, paused: bool, run_id: Option<&str>) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let resp: serde_json::Value = client.post_json(
        &format!("/api/runs/{run_id}/crew/pause"),
        &json!({ "paused": paused }),
    )?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else if paused {
        println!("crew '{run_id}' auto-communication paused");
    } else {
        let resumed = resp
            .get("resumed_invocations")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        println!("crew '{run_id}' auto-communication resumed ({resumed} invocation(s) unpaused)");
    }
    Ok(())
}

pub fn cmd_crew_land(
    opts: &RuntimeOpts,
    mode: Option<&str>,
    message: Option<&str>,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let resp: serde_json::Value = client.post_json(
        &format!("/api/runs/{run_id}/crew/land"),
        &json!({
            "mode": mode,
            "message": message,
        }),
    )?;
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        let status = resp
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("landed");
        let target = resp.get("target").and_then(|v| v.as_str()).unwrap_or("?");
        if let Some(commit) = resp.get("commit").and_then(|v| v.as_str()) {
            println!("crew trunk {status} on '{target}': {commit}");
        } else {
            println!("crew trunk {status} on '{target}'");
        }
    }
    Ok(())
}

pub fn cmd_crew_stop(
    opts: &RuntimeOpts,
    invocation: Option<&str>,
    chain: Option<&str>,
    run_id: Option<&str>,
) -> Result<()> {
    let run_id = resolve_agent_run_id(run_id)?;
    validate_path_segment("run id", &run_id)?;
    let client = RuntimeClient::new(opts);
    let resp: serde_json::Value = match (invocation, chain) {
        (Some(inv), None) => {
            validate_path_segment("invocation id", inv)?;
            client.post_json(
                &format!("/api/runs/{run_id}/crew/invocations/{inv}/stop"),
                &json!({}),
            )?
        }
        (None, Some(ch)) => {
            validate_path_segment("chain id", ch)?;
            client.post_json(
                &format!("/api/runs/{run_id}/crew/chains/{ch}/stop"),
                &json!({}),
            )?
        }
        _ => bail!("specify exactly one of --invocation <id> or --chain <id>"),
    };
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else if let Some(inv) = invocation {
        println!("stopped invocation {inv}");
    } else if let Some(ch) = chain {
        println!("stopped chain {ch}");
    }
    Ok(())
}

fn offline_crew_state(runs_root: &Path, run_id: &str) -> Result<serde_json::Value> {
    let state = load_run_from_disk(runs_root, run_id)?;
    let crew = state
        .crew
        .as_ref()
        .ok_or_else(|| anyhow!("run '{run_id}' is not a Crew run"))?;
    let members: Vec<serde_json::Value> = state
        .nodes
        .values()
        .map(|n| {
            json!({
                "id": n.id,
                "role": n.role,
                "harness": n.harness,
                "model": n.model,
                "permission_mode": n.permission_mode,
                "status": n.status,
                "resumable": n.resumable.unwrap_or(true),
                "has_session": n.session.is_some(),
                "active_invocation": crew.active_invocation_for(&n.id).map(|i| i.id.clone()),
                "queue_len": crew.queues.get(&n.id).map_or(0, Vec::len),
                "waiting_replies": crew.waiting_replies_for(&n.id),
            })
        })
        .collect();
    Ok(json!({
        "run_id": state.run_id,
        "version": crew.version,
        "auto_paused": crew.auto_paused,
        "config": crew.config,
        "members": members,
        "chains": crew.chains,
        "queues": crew.queues,
        "ask_waits": crew.ask_waits.values().collect::<Vec<_>>(),
        "messages_count": crew.messages.len(),
        "invocations_count": crew.invocations.len(),
        "artifacts_count": crew.artifacts.len(),
    }))
}

fn offline_crew_messages(
    runs_root: &Path,
    run_id: &str,
    after_seq: u64,
    limit: usize,
    member: Option<&str>,
    chain_id: Option<&str>,
) -> Result<serde_json::Value> {
    let state = load_run_from_disk(runs_root, run_id)?;
    let crew = state
        .crew
        .as_ref()
        .ok_or_else(|| anyhow!("run '{run_id}' is not a Crew run"))?;
    let limit = limit.clamp(1, 500);
    let filtered: Vec<_> = crew
        .messages
        .iter()
        .filter(|m| m.seq > after_seq)
        .filter(|m| chain_id.is_none_or(|cid| m.chain_id == cid))
        .filter(|m| member.is_none_or(|mem| m.author == mem || m.to.iter().any(|t| t == mem)))
        .collect();
    let has_more = filtered.len() > limit;
    let page: Vec<_> = filtered.into_iter().take(limit).cloned().collect();
    let next_after_seq = page.last().map_or(after_seq, |m| m.seq);
    Ok(json!({
        "version": crew.version,
        "messages": page,
        "has_more": has_more,
        "next_after_seq": next_after_seq,
    }))
}

fn offline_crew_artifacts(
    runs_root: &Path,
    run_id: &str,
    member: Option<&str>,
    invocation: Option<&str>,
    chain_id: Option<&str>,
) -> Result<serde_json::Value> {
    let state = load_run_from_disk(runs_root, run_id)?;
    let crew = state
        .crew
        .as_ref()
        .ok_or_else(|| anyhow!("run '{run_id}' is not a Crew run"))?;
    let chain_invs: Option<std::collections::HashSet<&str>> = chain_id.map(|cid| {
        crew.invocations
            .iter()
            .filter(|i| i.chain_id == cid)
            .map(|i| i.id.as_str())
            .collect()
    });
    let mut arts: Vec<_> = crew
        .artifacts
        .values()
        .filter(|a| member.is_none_or(|m| a.member == m))
        .filter(|a| invocation.is_none_or(|i| a.invocation_id == i))
        .filter(|a| {
            chain_invs
                .as_ref()
                .is_none_or(|s| s.contains(a.invocation_id.as_str()))
        })
        .cloned()
        .collect();
    arts.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
    Ok(json!({ "artifacts": arts }))
}

fn offline_crew_artifact_bytes(
    runs_root: &Path,
    run_id: &str,
    artifact_id: &str,
) -> Result<Vec<u8>> {
    let state = load_run_from_disk(runs_root, run_id)?;
    let crew = state
        .crew
        .as_ref()
        .ok_or_else(|| anyhow!("run '{run_id}' is not a Crew run"))?;
    let art = crew
        .artifacts
        .get(artifact_id)
        .ok_or_else(|| anyhow!("no artifact '{artifact_id}' in crew '{run_id}'"))?;
    let run_dir = runs_root.join(run_id);
    let canonical_root = std::fs::canonicalize(&run_dir)
        .with_context(|| format!("resolving run dir {}", run_dir.display()))?;
    let target = run_dir.join(&art.path);
    let canonical = std::fs::canonicalize(&target)
        .with_context(|| format!("resolving artifact {}", target.display()))?;
    anyhow::ensure!(
        canonical.starts_with(&canonical_root),
        "artifact path escapes run directory"
    );
    std::fs::read(&canonical).with_context(|| format!("reading artifact {}", canonical.display()))
}

// --------------------------------------------------------------------------
// Formatting helpers
// --------------------------------------------------------------------------

fn is_run_terminal(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Completed | RunStatus::Failed | RunStatus::Stopped
    )
}

fn run_status_label(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Created => "created",
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Stopped => "stopped",
    }
}

fn print_nodes_table(state: &RunState) {
    println!(
        "{:<22} {:<10} {:<10} {:<22} DEPENDS ON",
        "NODE", "STATUS", "HARNESS", "MODEL"
    );
    for id in team::ordered_node_ids(state) {
        let Some(n) = state.nodes.get(&id) else {
            continue;
        };
        let deps = if n.depends_on.is_empty() {
            "-".to_string()
        } else {
            n.depends_on.join(", ")
        };
        println!(
            "{:<22} {:<10} {:<10} {:<22} {}",
            n.id,
            n.status.label(),
            n.harness,
            n.model.as_deref().unwrap_or("-"),
            deps
        );
    }
}

fn unique_node_id(state: &RunState, base: &str) -> String {
    let slug: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    let stem = if slug.is_empty() {
        "node".to_string()
    } else {
        slug
    };
    if !state.nodes.contains_key(&stem) {
        return stem;
    }
    for n in 2..=9999 {
        let candidate = format!("{stem}-{n}");
        if !state.nodes.contains_key(&candidate) {
            return candidate;
        }
    }
    format!("{stem}-{}", artifacts::next_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unique_node_id_increments_cleanly() {
        let meta = vec![
            ("reviewer".into(), "claude".into(), None, false, vec![]),
            ("reviewer-2".into(), "claude".into(), None, false, vec![]),
        ];
        let state = RunState::new(
            "r1".into(),
            "demo".into(),
            PathBuf::from("f.yml"),
            None,
            vec![vec!["reviewer".into(), "reviewer-2".into()]],
            &meta,
        );
        assert_eq!(unique_node_id(&state, "reviewer"), "reviewer-3");
        assert_eq!(unique_node_id(&state, "Researcher!"), "researcher");
    }

    #[test]
    fn disk_run_list_orders_legacy_runs_by_activity_evidence() {
        let root = std::env::temp_dir().join(crate::artifacts::new_run_id("disk-order"));
        std::fs::create_dir_all(&root).unwrap();
        let write_legacy =
            |name: &str, id_millis: u64, created_at: u64, evidence_at: u64, updated_at: u64| {
                let run_id = format!("{name}-{id_millis}");
                let dir = root.join(&run_id);
                std::fs::create_dir_all(&dir).unwrap();
                let mut state = RunState::new(
                    run_id,
                    name.into(),
                    dir.join("flow.yml"),
                    Some(dir.clone()),
                    vec![vec!["a".into()]],
                    &[("a".into(), "echo".into(), None, false, vec![])],
                );
                state.created_at = created_at;
                state.updated_at = updated_at;
                state.activity_at = None;
                state.status = RunStatus::Completed;
                let node = state.nodes.get_mut("a").unwrap();
                node.status = TaskStatus::Done;
                node.finished_at = Some(evidence_at);
                std::fs::write(
                    dir.join("state.json"),
                    serde_json::to_string_pretty(&state).unwrap(),
                )
                .unwrap();
            };
        write_legacy("disk-old", 1_700_000_000_001, 100, 300, 5_002);
        write_legacy("disk-fresh", 1_700_000_000_002, 110, 1_000, 5_000);
        write_legacy("disk-middle", 1_700_000_000_003, 120, 700, 5_001);

        let items = list_runs_from_disk(&root).unwrap();
        assert_eq!(
            items
                .iter()
                .map(|item| item.flow_name.as_str())
                .collect::<Vec<_>>(),
            vec!["disk-fresh", "disk-middle", "disk-old"]
        );
        assert_eq!(items[0].activity_at, Some(1_000));
        assert_eq!(items[0].created_at, Some(110));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_disk_inspection_hydrates_the_selected_runs_root_copy() {
        let root = std::env::temp_dir().join(crate::artifacts::new_run_id("disk-copy-hydrate"));
        let original_root = root.join("original");
        let copy_root = root.join("copy");
        let run_id = "same-copy".to_string();
        let original_dir = original_root.join(&run_id);
        let copy_dir = copy_root.join(&run_id);
        std::fs::create_dir_all(&original_dir).unwrap();
        std::fs::create_dir_all(&copy_dir).unwrap();

        let make = |dir: &Path, output: &str| {
            let mut state = RunState::new(
                run_id.clone(),
                "copy".into(),
                dir.join("flow.yml"),
                Some(dir.to_path_buf()),
                vec![vec!["a".into()]],
                &[("a".into(), "echo".into(), None, false, vec![])],
            );
            state.status = RunStatus::Completed;
            let emitter = crate::state::Emitter::new(state);
            let _ = emitter.mutate_node_detail("a", |node| {
                node.replace_output(output.to_owned());
            });
            emitter.set_status("a", TaskStatus::Done);
            emitter.persistence_snapshot()
        };
        let _original_projection = make(&original_dir, "ORIGINAL-OUTPUT");
        let mut copied_projection = make(&copy_dir, "COPY-OUTPUT");
        // The copied state deliberately retains the original absolute out_dir,
        // as an old state.json does after `cp -a`. Its journal metadata still
        // belongs to the copied journal bytes; offline inspection must rebind
        // only the provenance path to the directory selected through --runs-root.
        copied_projection.out_dir = Some(original_dir.clone());
        std::fs::write(
            copy_dir.join("state.json"),
            serde_json::to_vec_pretty(&copied_projection).unwrap(),
        )
        .unwrap();

        let inspected = load_run_from_disk(&copy_root, &run_id).unwrap();
        assert_eq!(inspected.nodes["a"].output, "COPY-OUTPUT");
        std::fs::remove_dir_all(&original_root).unwrap();
        let inspected = load_run_from_disk(&copy_root, &run_id).unwrap();
        assert_eq!(
            inspected.nodes["a"].output, "COPY-OUTPUT",
            "the copied journal remains sufficient after the original disappears"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn write_journaled_run(root: &Path, run_id: &str, output: &str) -> PathBuf {
        let run_dir = root.join(run_id);
        std::fs::create_dir_all(&run_dir).unwrap();
        let mut state = RunState::new(
            run_id.to_string(),
            "strict".into(),
            run_dir.join("flow.yml"),
            Some(run_dir.clone()),
            vec![vec!["a".into()]],
            &[("a".into(), "echo".into(), None, false, vec![])],
        );
        state.status = RunStatus::Completed;
        let emitter = crate::state::Emitter::new(state);
        let _ = emitter.mutate_node_detail("a", |node| {
            node.replace_output(output.to_owned());
        });
        emitter.set_status("a", TaskStatus::Done);
        std::fs::write(
            run_dir.join("state.json"),
            serde_json::to_vec_pretty(&emitter.persistence_snapshot()).unwrap(),
        )
        .unwrap();
        run_dir
    }

    #[test]
    fn offline_disk_inspection_fails_closed_when_a_detail_journal_is_missing() {
        let root = std::env::temp_dir().join(crate::artifacts::new_run_id("disk-strict-hydrate"));
        std::fs::create_dir_all(&root).unwrap();
        let run_id = "strict-run";
        let run_dir = write_journaled_run(&root, run_id, &"x".repeat(128));
        let journal = run_dir.join("tasks/a/activity.jsonl");
        assert!(journal.is_file(), "fixture must really be journaled");
        std::fs::remove_file(&journal).unwrap();

        let error = load_run_from_disk(&root, run_id).unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("loading detail journal for 'a'"),
            "error must name the unreadable journal, got: {rendered}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    fn serve_one_http_response(status_line: &str, body: &str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let response = format!(
            "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://{addr}")
    }

    fn client_for(endpoint: &str, runs_root: &Path) -> RuntimeClient {
        RuntimeClient::new(&RuntimeOpts {
            endpoint: Some(endpoint.to_string()),
            runs_root: Some(runs_root.to_path_buf()),
            ..Default::default()
        })
    }

    #[test]
    fn live_server_500_is_not_masked_by_a_disk_fallback() {
        let root = std::env::temp_dir().join(crate::artifacts::new_run_id("live-500-fallback"));
        std::fs::create_dir_all(&root).unwrap();
        let run_id = "live-strict-run";
        write_journaled_run(&root, run_id, "DISK-OUTPUT");
        let endpoint = serve_one_http_response(
            "HTTP/1.1 500 Internal Server Error",
            r#"{"error":"loading detail journal for 'a': No such file or directory"}"#,
        );
        let client = client_for(&endpoint, &root);
        let error = client.get_run(run_id).unwrap_err();
        let rendered = format!("{error:#}");
        assert!(
            rendered.contains("HTTP 500"),
            "the server storage failure must surface instead of a disk fallback: {rendered}"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn live_server_404_still_falls_back_to_disk() {
        let root = std::env::temp_dir().join(crate::artifacts::new_run_id("live-404-fallback"));
        std::fs::create_dir_all(&root).unwrap();
        let run_id = "live-404-run";
        write_journaled_run(&root, run_id, "DISK-OUTPUT");
        let endpoint =
            serve_one_http_response("HTTP/1.1 404 Not Found", r#"{"error":"run not loaded"}"#);
        let client = client_for(&endpoint, &root);
        let state = client
            .get_run(run_id)
            .expect("a run the server does not manage remains offline-inspectable");
        assert_eq!(state.nodes["a"].output, "DISK-OUTPUT");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn format_http_error_extracts_json_message() {
        assert_eq!(
            format_http_error(403, r#"{"error":"agent token forbidden"}"#),
            "HTTP 403: agent token forbidden"
        );
        assert_eq!(format_http_error(500, ""), "HTTP 500");
    }

    #[test]
    fn validate_path_segment_blocks_traversal_and_url_injection() {
        assert!(validate_path_segment("run id", "demo-123_ok.1").is_ok());
        for bad in ["", ".", "..", "../other", "a/b", "a?b=1", "a#frag", "a\\b"] {
            assert!(
                validate_path_segment("run id", bad).is_err(),
                "expected '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn parse_finding_supports_contract_shapes() {
        let plain = parse_finding("close the EOF race");
        assert_eq!(plain.severity, crate::state::FindingSeverity::High);
        assert_eq!(plain.message, "close the EOF race");
        assert_eq!(plain.file, None);

        let msg = parse_finding("medium:missing regression coverage");
        assert_eq!(msg.severity, crate::state::FindingSeverity::Medium);
        assert_eq!(msg.message, "missing regression coverage");

        let located = parse_finding("blocker:src/runner/acp.rs:214:EOF race");
        assert_eq!(located.severity, crate::state::FindingSeverity::Blocker);
        assert_eq!(located.file.as_deref(), Some("src/runner/acp.rs"));
        assert_eq!(located.line, Some(214));
        assert_eq!(located.message, "EOF race");

        let colon = parse_finding("low:src/a.rs:7:message: with colon");
        assert_eq!(colon.message, "message: with colon");
    }

    #[test]
    fn findings_json_accepts_inline_array() {
        let args = VerdictArgs {
            findings_json: Some(r#"[{"severity":"info","message":"note"}]"#.into()),
            ..Default::default()
        };
        let findings = findings_from_args(&args).unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, crate::state::FindingSeverity::Info);
        assert_eq!(findings[0].message, "note");
    }

    fn subgraph_json(yaml: &str) -> serde_json::Value {
        let yaml: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
        serde_json::to_value(yaml).unwrap()
    }

    #[test]
    fn subgraph_batch_file_produces_batch_body_and_reason_override() {
        let dir = std::env::temp_dir().join(artifacts::new_run_id("zori-subgraph-test"));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("subgraph.yml");
        std::fs::write(
            &path,
            r#"
reason: file reason
tasks:
  - id: researcher
    husky: researcher
    in: Investigate ACP session loading
    out: Concise findings
    depends_on: []
  - id: implementer
    harness: codex
    model: gpt-6
    in: Implement the connector change
    depends_on: [researcher]
    skills: [zori-team]
    optional: false
    team_context: true
  - id: reviewer
    husky: reviewer
    in: Review the implementation
    depends_on: [implementer]
    reviews: implementer
    permission_mode: accept-edits
"#,
        )
        .unwrap();
        let body = serde_json::Value::Object(
            batch_body_from_file(&path, Some("override reason".to_string())).unwrap(),
        );
        assert_eq!(body["reason"], "override reason");
        let tasks = body["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0]["id"], "researcher");
        assert_eq!(tasks[0]["in"], "Investigate ACP session loading");
        assert_eq!(tasks[1]["depends_on"], json!(["researcher"]));
        assert_eq!(tasks[1]["team_context"], json!(true));
        assert_eq!(tasks[2]["reviews"], "implementer");
        assert!(tasks[0].get("spawned_by").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subgraph_batch_validation_rejects_malformed_shapes() {
        for (yaml, expected) in [
            ("reason: x\nextra: true\ntasks: []\n", "unknown top-level"),
            ("tasks: []\n", "non-empty"),
            ("tasks:\n  - id: a\n", "'in'"),
            ("tasks:\n  - id: a\n    in: x\n    env: {}\n", "unsupported field 'env'"),
            (
                "tasks:\n  - id: a\n    in: x\n  - id: a\n    in: y\n",
                "duplicates",
            ),
            (
                "tasks:\n  - id: a\n    in: x\n    depends_on: [b]\n  - id: b\n    in: y\n    depends_on: [a]\n",
                "cycle",
            ),
            (
                "tasks:\n  - id: r\n    in: x\n    reviews: target\n",
                "must also appear in depends_on",
            ),
            (
                "tasks:\n  - id: a\n    in: x\n    permission_mode: root\n",
                "unknown permission_mode",
            ),
            ("tasks:\n  - id: ..\n    in: x\n", "id must use"),
            (
                "tasks:\n  - id: r\n    in: x\n    depends_on: [self]\n    reviews: ''\n",
                "non-empty string",
            ),
        ] {
            let err = validate_subgraph_batch(&subgraph_json(yaml)).unwrap_err();
            assert!(
                err.to_string().contains(expected),
                "expected '{expected}' in '{err}' for {yaml}"
            );
        }
    }

    #[test]
    fn subgraph_batch_validation_accepts_self_and_external_references() {
        let value = subgraph_json(
            r#"
tasks:
  - id: helper
    in: independent helper
    depends_on: []
  - id: follower
    in: use caller and existing node
    depends_on: [self, existing-node]
  - id: reviewer
    in: review follower
    depends_on: [follower]
    reviews: follower
"#,
        );
        validate_subgraph_batch(&value).unwrap();
    }
}
