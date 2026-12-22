//! Live control-plane discovery and ephemeral per-node agent capability tokens.
//!
//! Two kinds of clients talk to a running `zori ui` console:
//! 1. **Human operators** from a shell (`zori runs`, `zori node ...`, `zori wait`),
//!    who locate the console via `--endpoint` / `ZORI_ENDPOINT` or the control
//!    file `<runs_root>/.zori-control.json` written by `zori ui`.
//! 2. **Agents inside a running node** (`zori whoami`, `zori team`, `zori context`,
//!    `zori output`, `zori fleet`), which receive `ZORI_ENDPOINT`, `ZORI_RUN_ID`,
//!    `ZORI_NODE_ID`, and an ephemeral scoped Bearer token `ZORI_TOKEN`.
//!
//! Agent tokens are minted in memory for a single attempt and revoked via RAII
//! drop as soon as that attempt finishes, stops, or panics. They never grant
//! console-admin privileges (settings, auth, self-update, or other runs).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Prefix distinguishing ephemeral per-node agent tokens from operator Bearer
/// tokens (`zori_...`) stored in `~/.zori/auth.json`.
pub const AGENT_TOKEN_PREFIX: &str = "zori_node_";

/// Control metadata file written inside `runs_root` while `zori ui` is running.
pub const CONTROL_FILE_NAME: &str = ".zori-control.json";

/// Environment variable names used to pass runtime context to a child node.
pub const ENV_RUN_ID: &str = "ZORI_RUN_ID";
pub const ENV_NODE_ID: &str = "ZORI_NODE_ID";
pub const ENV_INVOCATION_ID: &str = "ZORI_INVOCATION_ID";
pub const ENV_ENDPOINT: &str = "ZORI_ENDPOINT";
pub const ENV_TOKEN: &str = "ZORI_TOKEN";

/// Capabilities granted to an ephemeral per-node agent token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentScope {
    /// Read run state, flow spec, events, node transcripts, and team context of `claims.run_id`.
    ReadRun,
    /// Read available fleet models, huskies, skills, harnesses, and catalog.
    ReadFleet,
    /// Create one guarded node in the live run graph.
    Spawn,
    /// Submit structured feedback/verdicts on `claims.run_id`.
    Feedback,
    /// Participate in a Crew run: inspect crew state/messages/artifacts and call `/crew/say` + `/crew/publish`.
    Crew,
    /// Initiate participant-side Crew trunk landing (`/crew/land`) when the
    /// member is explicitly listed in `crew.land.members`.
    CrewLand,
}

impl AgentScope {
    /// Default read-only scopes granted to every node in a live `zori ui` run.
    pub fn read_only() -> Vec<Self> {
        vec![Self::ReadRun, Self::ReadFleet]
    }

    /// Scopes granted to a running member inside a Crew run.
    pub fn crew() -> Vec<Self> {
        vec![Self::ReadRun, Self::ReadFleet, Self::Crew]
    }
}

/// Claims bound to one live attempt's ephemeral agent token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentClaims {
    pub run_id: String,
    pub node_id: String,
    pub scopes: Vec<AgentScope>,
    pub depth: u32,
    pub invocation_id: Option<String>,
}

impl AgentClaims {
    pub fn has_scope(&self, scope: AgentScope) -> bool {
        self.scopes.contains(&scope)
    }
}

/// In-memory registry of active per-node agent tokens (stored as SHA-256
/// digests, never plaintext).
#[derive(Clone, Default)]
pub struct AgentTokenStore {
    tokens: Arc<Mutex<HashMap<[u8; 32], AgentClaims>>>,
}

impl AgentTokenStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Mint a fresh 256-bit random token bound to `claims`. Revoked
    /// automatically when the returned [`IssuedAgentToken`] is dropped.
    pub fn issue(&self, claims: AgentClaims) -> Result<IssuedAgentToken> {
        let mut raw = [0u8; 32];
        SystemRandom::new()
            .fill(&mut raw)
            .map_err(|_| anyhow!("system RNG failed while issuing agent token"))?;
        let plaintext = format!("{AGENT_TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw));
        let digest = token_digest(&plaintext);
        self.tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(digest, claims);
        Ok(IssuedAgentToken {
            plaintext,
            digest,
            store: self.clone(),
        })
    }

    /// Verify a candidate Bearer token. Returns `Some(claims)` only if it is
    /// an active `zori_node_*` token.
    pub fn verify(&self, candidate: &str) -> Option<AgentClaims> {
        if !is_agent_token(candidate) {
            return None;
        }
        let digest = token_digest(candidate);
        self.tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&digest)
            .cloned()
    }

    /// Whether a digest admitted at connection time is still active.
    pub fn is_digest_active(&self, digest: &[u8; 32]) -> bool {
        self.tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(digest)
    }

    fn revoke_digest(&self, digest: &[u8; 32]) {
        self.tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(digest);
    }

    /// Number of currently active agent tokens (for diagnostics and tests).
    pub fn active_count(&self) -> usize {
        self.tokens.lock().unwrap_or_else(|p| p.into_inner()).len()
    }
}

/// RAII handle holding an active ephemeral agent token. Dropping it revokes
/// the token immediately so finished/stopped/panicked attempts lose access.
pub struct IssuedAgentToken {
    plaintext: String,
    digest: [u8; 32],
    store: AgentTokenStore,
}

impl IssuedAgentToken {
    pub fn token(&self) -> &str {
        &self.plaintext
    }
}

impl Drop for IssuedAgentToken {
    fn drop(&mut self) {
        self.store.revoke_digest(&self.digest);
    }
}

/// Runtime control plane handle attached to a `TrackedRun` hosted by `zori ui`.
#[derive(Clone)]
pub struct RunControl {
    pub endpoint: String,
    pub tokens: AgentTokenStore,
    pub scopes: Vec<AgentScope>,
}

impl RunControl {
    pub fn new(endpoint: String, tokens: AgentTokenStore) -> Self {
        Self {
            endpoint,
            tokens,
            scopes: AgentScope::read_only(),
        }
    }
}

/// Returns `true` when `token` carries the ephemeral agent-token prefix.
pub fn is_agent_token(token: &str) -> bool {
    token.starts_with(AGENT_TOKEN_PREFIX) && token.len() > AGENT_TOKEN_PREFIX.len()
}

/// Digest of the bearer credential admitted as an agent token. Auth middleware
/// attaches this to the request so long-lived handlers (SSE) can notice a
/// later revocation instead of trusting the one-time connection check forever.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AgentTokenDigest(pub [u8; 32]);

pub(crate) fn token_digest(token: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hasher.finalize().into()
}

/// Metadata written to `<runs_root>/.zori-control.json` while `zori ui` is up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ControlFile {
    pub endpoint: String,
    pub pid: u32,
    pub runs_root: PathBuf,
    pub auth_enabled: bool,
    pub started_at: u64,
}

/// RAII guard that removes `<runs_root>/.zori-control.json` on shutdown,
/// provided the file still belongs to this process's PID.
pub struct ControlFileGuard {
    path: PathBuf,
    pid: u32,
}

impl ControlFileGuard {
    /// Atomically write `<runs_root>/.zori-control.json` (0600 on Unix).
    pub fn write(runs_root: &Path, endpoint: String, auth_enabled: bool) -> Result<Self> {
        std::fs::create_dir_all(runs_root)
            .with_context(|| format!("creating runs root {}", runs_root.display()))?;
        let pid = std::process::id();
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let abs_root = crate::artifacts::absolute(runs_root);
        let record = ControlFile {
            endpoint,
            pid,
            runs_root: abs_root,
            auth_enabled,
            started_at,
        };
        let path = control_file_path(runs_root);
        let tmp = runs_root.join(format!("{CONTROL_FILE_NAME}.{pid}.tmp"));
        let bytes = serde_json::to_vec_pretty(&record).context("serializing control metadata")?;
        write_private_file(&tmp, &bytes)?;
        std::fs::rename(&tmp, &path)
            .with_context(|| format!("activating control file {}", path.display()))?;
        Ok(Self { path, pid })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ControlFileGuard {
    fn drop(&mut self) {
        let owns = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|raw| serde_json::from_str::<ControlFile>(&raw).ok())
            .is_some_and(|meta| meta.pid == self.pid);
        if owns {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

pub fn control_file_path(runs_root: &Path) -> PathBuf {
    runs_root.join(CONTROL_FILE_NAME)
}

/// Discover a live control server from `<runs_root>/.zori-control.json`.
/// Returns `None` if the file is absent, malformed, or points to a dead PID.
pub fn discover_control(runs_root: &Path) -> Option<ControlFile> {
    let path = control_file_path(runs_root);
    let raw = std::fs::read_to_string(&path).ok()?;
    let meta: ControlFile = serde_json::from_str(&raw).ok()?;
    if meta.endpoint.trim().is_empty() || !pid_is_alive(meta.pid) {
        return None;
    }
    Some(meta)
}

/// Derive a reachable local HTTP endpoint from the console's actual bound
/// socket address. Wildcard binds (`0.0.0.0` / `::`) map to loopback so local
/// CLI clients and spawned agents always send a valid allowed `Host`.
pub fn local_endpoint_for(addr: SocketAddr) -> String {
    let port = addr.port();
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => format!("http://127.0.0.1:{port}"),
        IpAddr::V4(ip) => format!("http://{ip}:{port}"),
        IpAddr::V6(ip) if ip.is_unspecified() => format!("http://[::1]:{port}"),
        IpAddr::V6(ip) => format!("http://[{ip}]:{port}"),
    }
}

/// Check whether an agent carrying `claims` may access `method` + `path`.
pub fn agent_route_allowed(method: &str, path: &str, claims: &AgentClaims) -> bool {
    let is_get = method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD");
    if is_get && path == "/api/agent/whoami" {
        return true;
    }
    if is_get
        && matches!(
            path,
            "/api/fleet" | "/api/skills" | "/api/harnesses" | "/api/catalog"
        )
    {
        return claims.has_scope(AgentScope::ReadFleet);
    }

    let Some(rest) = path.strip_prefix("/api/runs/") else {
        return false;
    };
    let (run_id, tail) = match rest.split_once('/') {
        Some((id, tail)) => (id, Some(tail)),
        None => (rest, None),
    };
    if run_id != claims.run_id {
        return false;
    }

    match (method, tail) {
        (m, None) if m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD") => {
            claims.has_scope(AgentScope::ReadRun)
        }
        (m, Some("flow" | "events" | "ui-events" | "ui-state" | "actions" | "messages"))
            if m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD") =>
        {
            claims.has_scope(AgentScope::ReadRun)
        }
        ("POST", Some("messages")) => claims.has_scope(AgentScope::ReadRun),
        (m, Some(t))
            if (m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD"))
                && (single_segment_after(t, "transcript/")
                    || single_segment_after(t, "team-context/")
                    || t.strip_prefix("nodes/")
                        .and_then(|rest| rest.strip_suffix("/details"))
                        .is_some_and(|node| !node.is_empty() && !node.contains('/'))) =>
        {
            claims.has_scope(AgentScope::ReadRun)
        }
        // Raw graph patches stay operator-only: they can remove/unwire nodes
        // and bypass every orchestration guardrail. Dynamic agents receive the
        // deliberately narrow spawn/verdict mutations instead.
        ("POST", Some("spawn")) => claims.has_scope(AgentScope::Spawn),
        ("POST", Some("verdict")) => claims.has_scope(AgentScope::Feedback),
        // Crew scoped read + say/publish endpoints (author and invocation_id
        // always come strictly from `AgentClaims`, never from request body).
        (m, Some("crew/state" | "crew/messages" | "crew/invocations" | "crew/artifacts"))
            if m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD") =>
        {
            claims.has_scope(AgentScope::Crew)
        }
        (m, Some(t))
            if (m.eq_ignore_ascii_case("GET") || m.eq_ignore_ascii_case("HEAD"))
                && single_segment_after(t, "crew/artifacts/") =>
        {
            claims.has_scope(AgentScope::Crew)
        }
        ("POST", Some("crew/say" | "crew/publish")) => claims.has_scope(AgentScope::Crew),
        ("POST", Some("crew/land")) => claims.has_scope(AgentScope::CrewLand),
        _ => false,
    }
}

fn single_segment_after(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("writing {}", path.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("writing {}", path.display()))?;
        f.sync_all()
            .with_context(|| format!("syncing {}", path.display()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
    }
}

#[cfg(unix)]
pub(crate) fn pid_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(not(unix))]
pub(crate) fn pid_is_alive(pid: u32) -> bool {
    pid != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issued_token_verifies_until_dropped() {
        let store = AgentTokenStore::new();
        let claims = AgentClaims {
            run_id: "demo-1".into(),
            node_id: "worker".into(),
            scopes: AgentScope::read_only(),
            depth: 0,
            invocation_id: None,
        };
        let issued = store.issue(claims.clone()).unwrap();
        let raw = issued.token().to_string();
        assert!(is_agent_token(&raw));
        assert_eq!(store.active_count(), 1);
        assert_eq!(store.verify(&raw), Some(claims));
        assert_eq!(store.verify("zori_not_agent"), None);

        drop(issued);
        assert_eq!(store.active_count(), 0);
        assert_eq!(store.verify(&raw), None);
    }

    #[test]
    fn agent_route_authorization_scopes_to_own_run() {
        let claims = AgentClaims {
            run_id: "run-a".into(),
            node_id: "backend".into(),
            scopes: AgentScope::read_only(),
            depth: 0,
            invocation_id: None,
        };
        assert!(agent_route_allowed("GET", "/api/runs/run-a", &claims));
        assert!(agent_route_allowed("GET", "/api/runs/run-a/flow", &claims));
        assert!(agent_route_allowed(
            "GET",
            "/api/runs/run-a/events",
            &claims
        ));
        assert!(agent_route_allowed(
            "GET",
            "/api/runs/run-a/ui-events",
            &claims
        ));
        assert!(agent_route_allowed(
            "GET",
            "/api/runs/run-a/ui-state",
            &claims
        ));
        assert!(agent_route_allowed(
            "GET",
            "/api/runs/run-a/nodes/backend/details",
            &claims
        ));
        assert!(agent_route_allowed(
            "GET",
            "/api/runs/run-a/transcript/architect",
            &claims
        ));
        assert!(agent_route_allowed("GET", "/api/fleet", &claims));
        assert!(agent_route_allowed("GET", "/api/skills", &claims));
        assert!(agent_route_allowed(
            "GET",
            "/api/runs/run-a/messages",
            &claims
        ));
        assert!(agent_route_allowed(
            "POST",
            "/api/runs/run-a/messages",
            &claims
        ));

        assert!(!agent_route_allowed(
            "GET",
            "/api/runs/run-a/nodes/backend/extra/details",
            &claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/nodes/backend/details",
            &claims
        ));

        // Forbidden: other runs, admin routes, mutation routes without scope.
        assert!(!agent_route_allowed("GET", "/api/runs", &claims));
        assert!(!agent_route_allowed("GET", "/api/runs/run-b", &claims));
        assert!(!agent_route_allowed(
            "GET",
            "/api/runs/run-b/messages",
            &claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-b/messages",
            &claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/stop",
            &claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/steer",
            &claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/patch",
            &claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/update-node",
            &claims
        ));
        assert!(!agent_route_allowed("GET", "/api/settings", &claims));
        assert!(!agent_route_allowed("POST", "/api/update", &claims));
        assert!(!agent_route_allowed("PUT", "/api/fleet", &claims));

        // Spawn/feedback scopes unlock only the narrow mutation endpoints on
        // the token's own run; raw patch and operator action decisions remain forbidden.
        let mut spawn_claims = claims.clone();
        spawn_claims.scopes.push(AgentScope::Spawn);
        spawn_claims.scopes.push(AgentScope::Feedback);
        assert!(agent_route_allowed(
            "POST",
            "/api/runs/run-a/spawn",
            &spawn_claims
        ));
        assert!(agent_route_allowed(
            "POST",
            "/api/runs/run-a/verdict",
            &spawn_claims
        ));
        assert!(agent_route_allowed(
            "GET",
            "/api/runs/run-a/actions",
            &spawn_claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-b/spawn",
            &spawn_claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/patch",
            &spawn_claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/actions/act-1/approve",
            &spawn_claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/actions/act-1/reject",
            &spawn_claims
        ));

        // Ordinary Crew participation does not imply participant landing; the
        // dedicated crew-land scope is issued only to members in land.members.
        let mut crew_claims = claims.clone();
        crew_claims.scopes.push(AgentScope::Crew);
        assert!(agent_route_allowed(
            "POST",
            "/api/runs/run-a/crew/say",
            &crew_claims
        ));
        assert!(!agent_route_allowed(
            "POST",
            "/api/runs/run-a/crew/land",
            &crew_claims
        ));
        crew_claims.scopes.push(AgentScope::CrewLand);
        assert!(agent_route_allowed(
            "POST",
            "/api/runs/run-a/crew/land",
            &crew_claims
        ));
    }

    #[test]
    fn control_file_guard_writes_discovers_and_cleans_up() {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id("zori-ctrl-test"));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let guard =
                ControlFileGuard::write(&dir, "http://127.0.0.1:9999".into(), true).unwrap();
            let discovered = discover_control(&dir).expect("live control file");
            assert_eq!(discovered.endpoint, "http://127.0.0.1:9999");
            assert_eq!(discovered.pid, std::process::id());
            assert!(discovered.auth_enabled);
            assert!(guard.path().is_file());
        }
        assert!(!control_file_path(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_endpoint_normalizes_wildcards() {
        assert_eq!(
            local_endpoint_for("0.0.0.0:8787".parse().unwrap()),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            local_endpoint_for("[::]:8787".parse().unwrap()),
            "http://[::1]:8787"
        );
        assert_eq!(
            local_endpoint_for("127.0.0.1:9000".parse().unwrap()),
            "http://127.0.0.1:9000"
        );
    }
}
