//! Console authentication: Argon2id password store (`~/.zori/auth.json`),
//! HMAC-SHA256 session cookies, SHA-256 Bearer tokens, brute-force rate
//! limiting, and `--public-url` parsing.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq as _;

/// Session cookie name set on successful login.
pub const SESSION_COOKIE_NAME: &str = "zori_session";
/// Lifetime of an issued session cookie (30 days).
pub const SESSION_TTL_SECS: u64 = 30 * 24 * 60 * 60;
/// Minimum password length enforced when configuring password auth.
pub const MIN_PASSWORD_LEN: usize = 8;

/// Prefix for generated API/Bearer tokens so secrets are recognisable in logs
/// and secret scanners.
const TOKEN_PREFIX: &str = "zori_";
/// Max concurrent Argon2id verifications so login bursts cannot OOM or starve
/// the async runtime.
const MAX_CONCURRENT_VERIFIES: usize = 4;
/// Rolling window for per-client failed sign-in counting (5 minutes).
const RATE_WINDOW_SECS: u64 = 5 * 60;
/// Failed attempts tolerated in `RATE_WINDOW_SECS` before progressive cooldown.
const RATE_FREE_ATTEMPTS: usize = 5;
/// Global failed attempts ceiling per 60 seconds across all clients.
const GLOBAL_RATE_WINDOW_SECS: u64 = 60;
const GLOBAL_RATE_LIMIT: usize = 40;
/// Cap on tracked client buckets in memory.
const MAX_RATE_BUCKETS: usize = 4096;
/// Cap on the in-memory revocation cache. Durable per-nonce files remain
/// authoritative even when cache entries are evicted.
const MAX_REVOKED_CACHE: usize = 4096;

/// Serialize on-disk read-modify-writes to `auth.json` within one process.
static AUTH_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Path to the personal auth store (`~/.zori/auth.json`).
pub fn store_path() -> PathBuf {
    crate::skills::personal_dir().join("auth.json")
}

/// Companion revocation directory (`~/.zori/auth-revoked.d/`) derived from
/// the auth store path. Each revoked session nonce is one small independent
/// file, so concurrent or multiple consoles sharing the same `HOME` cannot
/// overwrite each other's logout revocations with stale snapshots.
pub fn revoked_dir_for(auth_path: &Path) -> PathBuf {
    auth_path.with_file_name("auth-revoked.d")
}

/// Pre-release single-file revocation store. Read for compatibility and
/// removed on key rotation/disable, but no longer written: replacing one JSON
/// snapshot is inherently racy across concurrent zori instances.
fn legacy_revoked_path_for(auth_path: &Path) -> PathBuf {
    auth_path.with_file_name("auth-revoked.json")
}

fn valid_session_nonce(nonce: &str) -> bool {
    !nonce.is_empty()
        && nonce.len() <= 128
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Auth secret environment variables that must never be inherited by spawned
/// agents, `check:` shell commands, or helper CLIs (while remaining available
/// to `exec()` self-update restarts).
pub const AUTH_SECRET_ENV_VARS: &[&str] = &[
    "ZORI_AUTH_PASSWORD",
    "ZORI_AUTH_PASSWORD_HASH",
    "ZORI_AUTH_TOKEN",
    "ZORI_AUTH_SESSION_SECRET",
];

/// Strip Zori auth secrets from a `tokio::process::Command` before spawn.
pub fn scrub_tokio_command(cmd: &mut tokio::process::Command) {
    for var in AUTH_SECRET_ENV_VARS {
        cmd.env_remove(var);
    }
}

/// Strip Zori auth secrets from a `std::process::Command` before spawn.
pub fn scrub_std_command(cmd: &mut std::process::Command) {
    for var in AUTH_SECRET_ENV_VARS {
        cmd.env_remove(var);
    }
}

/// On-disk representation of `~/.zori/auth.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AuthStore {
    /// Argon2id PHC string (`$argon2id$v=19$...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
    /// 32 random bytes encoded as unpadded URL-safe base64.
    /// Rotating this immediately invalidates every active browser session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_secret: Option<String>,
    /// Named API / Bearer tokens (stored as SHA-256 hex digests only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<ApiTokenRecord>,
}

/// Metadata + digest of one API/Bearer token stored in `~/.zori/auth.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiTokenRecord {
    pub id: String,
    pub name: String,
    pub sha256: String,
    pub created_at: u64,
}

/// Environment variable overrides read at `zori ui` startup.
#[derive(Clone, Debug, Default)]
pub struct AuthEnv {
    pub password_hash: Option<String>,
    pub password: Option<String>,
    pub token: Option<String>,
    pub session_secret: Option<String>,
}

impl AuthEnv {
    pub fn from_process() -> Self {
        Self {
            password_hash: non_empty_env("ZORI_AUTH_PASSWORD_HASH"),
            password: non_empty_env("ZORI_AUTH_PASSWORD"),
            token: non_empty_env("ZORI_AUTH_TOKEN"),
            session_secret: non_empty_env("ZORI_AUTH_SESSION_SECRET"),
        }
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Canonicalised public origin from `--public-url` / `ZORI_PUBLIC_URL`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicUrl {
    scheme: String,
    host: String,
    port: Option<u16>,
    origin: String,
}

impl PublicUrl {
    /// Parse `http(s)://host[:port][/]`. Rejects paths, query strings,
    /// fragments, userinfo, and unknown schemes so the origin is unambiguous.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim().trim_end_matches('/');
        let (scheme_raw, rest) = trimmed
            .split_once("://")
            .ok_or_else(|| anyhow!("public URL '{raw}' must start with https:// or http://"))?;
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            bail!("public URL '{raw}' must use http:// or https://");
        }
        if rest.is_empty() {
            bail!("public URL '{raw}' is missing a hostname");
        }
        if rest.contains(['/', '?', '#', '@']) || rest.chars().any(char::is_whitespace) {
            bail!(
                "public URL '{raw}' must be a bare origin like https://zori.example.com (no path, query or credentials)"
            );
        }

        let (host, port) = split_authority(rest)
            .ok_or_else(|| anyhow!("public URL '{raw}' has an invalid host or port"))?;
        if host.is_empty() {
            bail!("public URL '{raw}' is missing a hostname");
        }

        let default_port = if scheme == "https" { 443 } else { 80 };
        let canonical_port = port.filter(|&p| p != default_port);
        let host_fmt = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let origin = match canonical_port {
            Some(p) => format!("{scheme}://{host_fmt}:{p}"),
            None => format!("{scheme}://{host_fmt}"),
        };

        Ok(Self {
            scheme,
            host,
            port: canonical_port,
            origin,
        })
    }

    pub fn is_https(&self) -> bool {
        self.scheme == "https"
    }

    /// Lowercased hostname without port or IPv6 brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Canonical `scheme://host[:port]` (default port omitted).
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Explicit non-default port, if any.
    pub fn port(&self) -> Option<u16> {
        self.port
    }
}

fn split_authority(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        if host.is_empty() || !host.contains(':') {
            return None;
        }
        let port = if after.is_empty() {
            None
        } else {
            let port_str = after.strip_prefix(':')?;
            if port_str.is_empty() {
                return None;
            }
            Some(port_str.parse::<u16>().ok()?)
        };
        Some((host.to_ascii_lowercase(), port))
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.contains(':') || host.is_empty() || port_str.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        Some((host.to_ascii_lowercase(), Some(port)))
    } else {
        Some((authority.to_ascii_lowercase(), None))
    }
}

/// Read `~/.zori/auth.json`. Returns `Ok(None)` when missing; fails CLOSED on
/// unreadable or malformed files so a damaged file can never silently disable
/// authentication.
pub fn load_store(path: &Path) -> Result<Option<AuthStore>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let store: AuthStore = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "parsing {} (fix or recreate via `zori auth`)",
            path.display()
        )
    })?;
    if let Some(ref hash) = store.password_hash {
        validate_password_hash(hash)
            .with_context(|| format!("invalid password_hash in {}", path.display()))?;
    }
    if let Some(ref secret) = store.session_secret {
        decode_secret_bytes(secret)
            .with_context(|| format!("invalid session_secret in {}", path.display()))?;
    }
    for tok in &store.tokens {
        decode_hex_32(&tok.sha256).with_context(|| {
            format!(
                "invalid sha256 digest for token '{}' in {}",
                tok.id,
                path.display()
            )
        })?;
    }
    Ok(Some(store))
}

/// Atomically persist `AuthStore` with `0o600` permissions on Unix.
pub fn save_store(path: &Path, store: &AuthStore) -> Result<()> {
    let body = serde_json::to_vec_pretty(store)?;
    write_atomic_0600(path, &body, ".auth")
}

fn write_atomic_0600(path: &Path, body: &[u8], prefix: &str) -> Result<()> {
    let parent = path
        .parent()
        .context("auth store path has no parent directory")?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let tmp = parent.join(format!(
        "{prefix}-{}-{}.tmp",
        std::process::id(),
        crate::artifacts::next_millis()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut pending = options
        .open(&tmp)
        .with_context(|| format!("opening {} for writing", tmp.display()))?;
    let result = pending.write_all(body).and_then(|()| pending.sync_all());
    drop(pending);
    let result = result
        .with_context(|| format!("writing {}", tmp.display()))
        .and_then(|()| {
            fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
        });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

/// Load revocations written by the pre-release single-file implementation.
/// The file is never rewritten by this version, so reading it cannot reintroduce
/// the stale-snapshot overwrite race.
fn load_legacy_revoked(path: &Path, now: u64) -> Result<HashMap<String, u64>> {
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut map: HashMap<String, u64> = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "parsing {} (remove it and run `zori auth revoke` if damaged)",
            path.display()
        )
    })?;
    map.retain(|_, &mut exp| exp >= now);
    Ok(map)
}

/// Load persisted logged-out session nonces from `auth-revoked.d`. Returns an
/// empty map when missing; fails CLOSED on unreadable or malformed entries so a
/// damaged revocation store cannot resurrect cookies after a restart.
fn load_revoked(dir: &Path, legacy_path: &Path, now: u64) -> Result<HashMap<String, u64>> {
    let mut map = load_legacy_revoked(legacy_path, now)?;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(map),
        Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
    };
    for entry in entries {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        let name = entry.file_name();
        let Some(nonce) = name.to_str() else {
            bail!("non-UTF-8 filename in {}", dir.display());
        };
        // Temp files left by an interrupted atomic write are not revocations.
        if nonce.starts_with('.') {
            continue;
        }
        if !valid_session_nonce(nonce) {
            bail!(
                "invalid revocation filename '{}' in {}",
                nonce,
                dir.display()
            );
        }
        let file_type = entry
            .file_type()
            .with_context(|| format!("reading file type in {}", dir.display()))?;
        if !file_type.is_file() {
            bail!(
                "revocation '{}' in {} is not a regular file",
                nonce,
                dir.display()
            );
        }
        let path = entry.path();
        let bytes = fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        let text = std::str::from_utf8(&bytes).with_context(|| {
            format!(
                "parsing {} (expected session expiry seconds)",
                path.display()
            )
        })?;
        let exp: u64 = text.trim().parse().with_context(|| {
            format!(
                "parsing {} (expected session expiry seconds)",
                path.display()
            )
        })?;
        if exp >= now {
            map.insert(nonce.to_string(), exp);
        } else {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(map)
}

fn save_revoked_nonce(dir: &Path, nonce: &str, exp: u64) -> Result<()> {
    if !valid_session_nonce(nonce) {
        bail!("invalid session nonce shape");
    }
    write_atomic_0600(
        &dir.join(nonce),
        exp.to_string().as_bytes(),
        ".auth-revoked",
    )
}

fn remove_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

fn remove_tree_if_exists(path: &Path) -> Result<bool> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

fn clear_revocation_stores(auth_path: &Path) {
    let _ = remove_tree_if_exists(&revoked_dir_for(auth_path));
    let _ = remove_if_exists(&legacy_revoked_path_for(auth_path));
}

/// Set (or replace) the console password, rotating `session_secret` so all
/// existing browser sessions are invalidated.
pub fn set_password(path: &Path, password: &str) -> Result<()> {
    let hash = hash_password(password)?;
    let secret = generate_session_secret()?;
    let _guard = AUTH_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = load_store(path)?.unwrap_or_default();
    store.password_hash = Some(hash);
    store.session_secret = Some(secret);
    save_store(path, &store)?;
    clear_revocation_stores(path);
    Ok(())
}

/// Rotate `session_secret` to invalidate all active browser sessions without
/// changing the password or API tokens. Returns `false` if auth is not set up.
pub fn revoke_sessions(path: &Path) -> Result<bool> {
    let _guard = AUTH_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(mut store) = load_store(path)? else {
        return Ok(false);
    };
    store.session_secret = Some(generate_session_secret()?);
    save_store(path, &store)?;
    clear_revocation_stores(path);
    Ok(true)
}

/// Remove `~/.zori/auth.json` (and any companion revocation store) entirely.
/// Returns `true` if `auth.json` was removed.
pub fn disable_auth(path: &Path) -> Result<bool> {
    let _guard = AUTH_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    clear_revocation_stores(path);
    remove_if_exists(path)
}

/// Create a named Bearer token and persist only its SHA-256 hash.
/// Returns `(raw_token, record)`; `raw_token` is shown once and never stored.
pub fn add_token(path: &Path, name: &str) -> Result<(String, ApiTokenRecord)> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        bail!("token name cannot be empty");
    }
    let (raw, record) = generate_api_token(clean_name)?;
    let _guard = AUTH_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = load_store(path)?.unwrap_or_default();
    store.tokens.push(record.clone());
    save_store(path, &store)?;
    Ok((raw, record))
}

/// Revoke an API token by id or unique name.
pub fn revoke_token(path: &Path, id_or_name: &str) -> Result<Option<ApiTokenRecord>> {
    let needle = id_or_name.trim();
    if needle.is_empty() {
        bail!("token id or name cannot be empty");
    }
    let _guard = AUTH_WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(mut store) = load_store(path)? else {
        return Ok(None);
    };
    if let Some(pos) = store.tokens.iter().position(|t| t.id == needle) {
        let removed = store.tokens.remove(pos);
        save_store(path, &store)?;
        return Ok(Some(removed));
    }
    let name_matches: Vec<usize> = store
        .tokens
        .iter()
        .enumerate()
        .filter_map(|(idx, t)| (t.name == needle).then_some(idx))
        .collect();
    match name_matches.as_slice() {
        [] => Ok(None),
        [pos] => {
            let removed = store.tokens.remove(*pos);
            save_store(path, &store)?;
            Ok(Some(removed))
        }
        _ => bail!(
            "multiple tokens are named '{needle}'; revoke by token id (run `zori auth token list`)"
        ),
    }
}

/// Hash a password with Argon2id (OWASP default parameters) and random 128-bit salt.
pub fn hash_password(password: &str) -> Result<String> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        bail!("password must be at least {MIN_PASSWORD_LEN} characters long");
    }
    hash_password_unchecked(password)
}

fn hash_password_unchecked(password: &str) -> Result<String> {
    let mut salt_bytes = [0u8; 16];
    fill_random(&mut salt_bytes)?;
    let salt = SaltString::encode_b64(&salt_bytes)
        .map_err(|e| anyhow!("encoding password salt failed: {e}"))?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow!("hashing password failed: {e}"))?;
    Ok(hash.to_string())
}

/// Validate that a PHC string is a parseable Argon2 hash.
pub fn validate_password_hash(phc: &str) -> Result<()> {
    let parsed = PasswordHash::new(phc).map_err(|e| anyhow!("invalid PHC password hash: {e}"))?;
    let alg = parsed.algorithm.as_str();
    if !matches!(alg, "argon2id" | "argon2i" | "argon2d") {
        bail!("unsupported password hash algorithm '{alg}' (expected argon2id)");
    }
    Ok(())
}

/// Verify a plaintext password against a stored Argon2 PHC string.
pub fn verify_password(password: &str, phc: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(phc) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Generate 32 random bytes encoded as unpadded URL-safe base64.
pub fn generate_session_secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    fill_random(&mut bytes)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Generate a high-entropy Bearer token (`zori_<43 chars>`) and its hashed record.
pub fn generate_api_token(name: &str) -> Result<(String, ApiTokenRecord)> {
    let mut secret = [0u8; 32];
    fill_random(&mut secret)?;
    let mut id_bytes = [0u8; 4];
    fill_random(&mut id_bytes)?;
    let raw = format!("{TOKEN_PREFIX}{}", URL_SAFE_NO_PAD.encode(secret));
    let record = ApiTokenRecord {
        id: format!("tok_{}", hex_encode(&id_bytes)),
        name: name.to_string(),
        sha256: hex_encode(&sha256_bytes(raw.as_bytes())),
        created_at: now_secs(),
    };
    Ok((raw, record))
}

fn fill_random(buf: &mut [u8]) -> Result<()> {
    SystemRandom::new()
        .fill(buf)
        .map_err(|_| anyhow!("OS random number generator failed"))
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn decode_hex_32(hex: &str) -> Result<[u8; 32]> {
    if hex.len() != 64 {
        bail!("expected 64 hex chars, got {}", hex.len());
    }
    let mut out = [0u8; 32];
    let (pairs, _) = hex.as_bytes().as_chunks::<2>();
    for (i, chunk) in pairs.iter().enumerate() {
        let pair = std::str::from_utf8(chunk).map_err(|_| anyhow!("non-UTF-8 hex digest"))?;
        out[i] = u8::from_str_radix(pair, 16).map_err(|_| anyhow!("invalid hex digest"))?;
    }
    Ok(out)
}

fn decode_secret_bytes(encoded: &str) -> Result<Vec<u8>> {
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .map_err(|e| anyhow!("invalid base64url session_secret: {e}"))?;
    if bytes.len() < 32 {
        bail!("session_secret must be at least 32 bytes");
    }
    Ok(bytes)
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Parse a single cookie value from a raw `Cookie` header.
pub fn extract_cookie<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str> {
    for part in cookie_header.split(';') {
        let part = part.trim();
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        if k.trim() == name {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    None
}

/// Parse a `Bearer <token>` token from an `Authorization` header (RFC 7235
/// case-insensitive scheme).
pub fn extract_bearer(auth_header: &str) -> Option<&str> {
    let (scheme, rest) = auth_header.trim().split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = rest.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

/// Active runtime authentication engine held inside `AppState`.
pub struct RuntimeAuth {
    password_hash: Option<String>,
    session_key: Option<hmac::Key>,
    token_hashes: Vec<[u8; 32]>,
    revoked_sessions: Mutex<HashMap<String, u64>>,
    revoked_dir: Option<PathBuf>,
    login_limiter: LoginRateLimiter,
    verify_semaphore: Arc<tokio::sync::Semaphore>,
    secure_cookie: bool,
    trust_proxy: bool,
}

/// Outcome of acquiring a login verification slot before running Argon2id.
pub struct LoginSlot {
    permit: tokio::sync::OwnedSemaphorePermit,
    /// Cooldown seconds activated by this attempt if it does not succeed.
    pub cooldown_if_failed: Option<u64>,
}

/// Reason a login attempt was rejected before running Argon2id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginThrottle {
    /// Rate limit exceeded; retry after this many seconds.
    RateLimited(u64),
    /// Concurrent Argon2id worker cap reached.
    Busy,
}

impl Default for RuntimeAuth {
    fn default() -> Self {
        Self::disabled()
    }
}

impl RuntimeAuth {
    /// Auth disabled (loopback local-first default).
    pub fn disabled() -> Self {
        Self {
            password_hash: None,
            session_key: None,
            token_hashes: Vec::new(),
            revoked_sessions: Mutex::new(HashMap::new()),
            revoked_dir: None,
            login_limiter: LoginRateLimiter::default(),
            verify_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_VERIFIES)),
            secure_cookie: false,
            trust_proxy: false,
        }
    }

    /// Build runtime auth from `~/.zori/auth.json` + env overrides.
    pub fn load(
        path: &Path,
        env: &AuthEnv,
        secure_cookie: bool,
        trust_proxy: bool,
    ) -> Result<Self> {
        let file = load_store(path)?;

        let mut env_secret_seed: Option<String> = None;
        let password_hash = if let Some(ref phc) = env.password_hash {
            validate_password_hash(phc)
                .context("invalid ZORI_AUTH_PASSWORD_HASH (expected Argon2id PHC string)")?;
            env_secret_seed = Some(phc.clone());
            Some(phc.clone())
        } else if let Some(ref pw) = env.password {
            env_secret_seed = Some(pw.clone());
            Some(hash_password_unchecked(pw).context("hashing ZORI_AUTH_PASSWORD")?)
        } else {
            file.as_ref().and_then(|s| s.password_hash.clone())
        };

        let mut token_hashes: Vec<[u8; 32]> = Vec::new();
        if let Some(ref store) = file {
            for tok in &store.tokens {
                token_hashes.push(decode_hex_32(&tok.sha256)?);
            }
        }
        if let Some(ref env_tok) = env.token {
            token_hashes.push(sha256_bytes(env_tok.as_bytes()));
        }

        let session_key = if password_hash.is_some() {
            let key_bytes = if let Some(ref raw_secret) = env.session_secret {
                sha256_bytes(format!("zori-session-secret-v1:{raw_secret}").as_bytes()).to_vec()
            } else if let Some(ref seed) = env_secret_seed {
                // Deterministic key for env-only deploys so cookies survive
                // restarts and self-updates, while rotating automatically when
                // the env password changes.
                sha256_bytes(format!("zori-env-session-secret-v1:{seed}").as_bytes()).to_vec()
            } else if let Some(ref encoded) = file.as_ref().and_then(|s| s.session_secret.clone()) {
                decode_secret_bytes(encoded)?
            } else {
                // Auth file has password_hash without session_secret: derive
                // a process-local random key so cookies work securely.
                let mut bytes = [0u8; 32];
                fill_random(&mut bytes)?;
                bytes.to_vec()
            };
            Some(hmac::Key::new(hmac::HMAC_SHA256, &key_bytes))
        } else {
            None
        };

        let revoked_dir = revoked_dir_for(path);
        let revoked_sessions = if session_key.is_some() {
            load_revoked(&revoked_dir, &legacy_revoked_path_for(path), now_secs())?
        } else {
            HashMap::new()
        };

        Ok(Self {
            password_hash,
            session_key,
            token_hashes,
            revoked_sessions: Mutex::new(revoked_sessions),
            revoked_dir: Some(revoked_dir),
            login_limiter: LoginRateLimiter::default(),
            verify_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_VERIFIES)),
            secure_cookie,
            trust_proxy,
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.password_hash.is_some() || !self.token_hashes.is_empty()
    }

    pub fn has_password(&self) -> bool {
        self.password_hash.is_some()
    }

    pub fn token_count(&self) -> usize {
        self.token_hashes.len()
    }

    pub fn trust_proxy(&self) -> bool {
        self.trust_proxy
    }

    /// Issue a fresh signed session token valid until `now + SESSION_TTL_SECS`.
    pub fn issue_session(&self, now: u64) -> Result<String> {
        let key = self
            .session_key
            .as_ref()
            .ok_or_else(|| anyhow!("password auth is not enabled"))?;
        let mut nonce = [0u8; 16];
        fill_random(&mut nonce)?;
        let exp = now.saturating_add(SESSION_TTL_SECS);
        let payload = format!("v1.{exp}.{}", URL_SAFE_NO_PAD.encode(nonce));
        let tag = hmac::sign(key, payload.as_bytes());
        Ok(format!(
            "{payload}.{}",
            URL_SAFE_NO_PAD.encode(tag.as_ref())
        ))
    }

    /// Validate a session cookie value (signature, expiry, and logout revocation).
    /// The per-nonce revocation file is checked as well as the in-memory cache:
    /// another zori instance sharing this auth store may have logged the session
    /// out after this process started.
    pub fn verify_session(&self, value: &str, now: u64) -> bool {
        let Some((nonce, exp)) = self.parse_and_verify_session(value, now) else {
            return false;
        };
        {
            let revoked = self
                .revoked_sessions
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if revoked.contains_key(nonce) {
                return false;
            }
        }
        if let Some(ref dir) = self.revoked_dir {
            match fs::metadata(dir.join(nonce)) {
                Ok(_) => {
                    let mut revoked = self
                        .revoked_sessions
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    revoked.insert(nonce.to_string(), exp);
                    return false;
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                // A revocation store that cannot be inspected must fail closed.
                Err(_) => return false,
            }
        }
        true
    }

    /// Mark an active session cookie as logged out so replaying it fails
    /// immediately, in other zori instances, and across server restarts. The
    /// durable per-nonce file is written before the in-memory cache is updated;
    /// a persistence failure is returned to the caller instead of being
    /// silently downgraded to process-local logout. Ignores invalid cookies so
    /// unauthenticated callers cannot fill or write the revocation store.
    pub fn revoke_session_cookie(&self, value: &str, now: u64) -> Result<()> {
        let Some((nonce, exp)) = self.parse_and_verify_session(value, now) else {
            return Ok(());
        };
        if let Some(ref dir) = self.revoked_dir {
            save_revoked_nonce(dir, nonce, exp)?;
        }
        let mut revoked = self
            .revoked_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        revoked.retain(|_, &mut e| e >= now);
        if revoked.len() >= MAX_REVOKED_CACHE {
            if let Some(oldest_key) = revoked
                .iter()
                .min_by_key(|(_, &e)| e)
                .map(|(k, _)| k.clone())
            {
                revoked.remove(&oldest_key);
            }
        }
        revoked.insert(nonce.to_string(), exp);
        Ok(())
    }

    fn parse_and_verify_session<'a>(&self, value: &'a str, now: u64) -> Option<(&'a str, u64)> {
        let key = self.session_key.as_ref()?;
        let (payload, sig_b64) = value.rsplit_once('.')?;
        let mut parts = payload.split('.');
        let ver = parts.next()?;
        let exp_str = parts.next()?;
        let nonce = parts.next()?;
        if ver != "v1" || parts.next().is_some() || !valid_session_nonce(nonce) {
            return None;
        }
        let exp: u64 = exp_str.parse().ok()?;
        if now > exp || exp > now.saturating_add(SESSION_TTL_SECS).saturating_add(300) {
            return None;
        }
        let sig = URL_SAFE_NO_PAD.decode(sig_b64.as_bytes()).ok()?;
        hmac::verify(key, payload.as_bytes(), &sig).ok()?;
        Some((nonce, exp))
    }

    /// Constant-time verification of a `Bearer` API token.
    pub fn verify_bearer(&self, candidate: &str) -> bool {
        if self.token_hashes.is_empty() || candidate.is_empty() {
            return false;
        }
        let digest = sha256_bytes(candidate.as_bytes());
        let mut matched = false;
        for stored in &self.token_hashes {
            if bool::from(stored.ct_eq(&digest)) {
                matched = true;
            }
        }
        matched
    }

    /// Check rate limits, acquire an Argon2id concurrency permit, and charge
    /// the attempt UP FRONT before spawning Argon2id. Charging before `.await`
    /// ensures clients cannot evade rate limiting or burn unbounded CPU by
    /// aborting TCP connections mid-verification; a valid password refunds the
    /// charge via [`Self::record_login_success`].
    pub fn begin_login_attempt(
        &self,
        client_key: &str,
        now: u64,
    ) -> std::result::Result<LoginSlot, LoginThrottle> {
        let permit = self
            .verify_semaphore
            .clone()
            .try_acquire_owned()
            .map_err(|_| LoginThrottle::Busy)?;
        let cooldown_if_failed = self
            .login_limiter
            .begin_attempt(client_key, now)
            .map_err(LoginThrottle::RateLimited)?;
        Ok(LoginSlot {
            permit,
            cooldown_if_failed,
        })
    }

    /// Verify a login password off the async runtime using a pre-charged
    /// [`LoginSlot`]. The semaphore permit moves into the blocking task so it
    /// remains held until Argon2id completes even if the HTTP request is
    /// cancelled.
    pub async fn verify_password_with_slot(&self, password: String, slot: LoginSlot) -> bool {
        let Some(hash) = self.password_hash.clone() else {
            return false;
        };
        tokio::task::spawn_blocking(move || {
            let _permit = slot.permit;
            verify_password(&password, &hash)
        })
        .await
        .unwrap_or(false)
    }

    pub fn record_login_success(&self, client_key: &str) {
        self.login_limiter.record_success(client_key);
    }

    #[cfg(test)]
    pub(crate) fn available_verify_slots_for_test(&self) -> usize {
        self.verify_semaphore.available_permits()
    }

    #[cfg(test)]
    pub(crate) fn login_failure_count_for_test(&self, client_key: &str) -> usize {
        self.login_limiter
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .buckets
            .get(client_key)
            .map(|bucket| bucket.failures.len())
            .unwrap_or(0)
    }

    pub fn set_cookie_header(&self, value: &str, request_https: bool) -> String {
        let secure = if self.secure_cookie || request_https {
            "; Secure"
        } else {
            ""
        };
        format!(
            "{SESSION_COOKIE_NAME}={value}; HttpOnly; SameSite=Lax; Path=/; Max-Age={SESSION_TTL_SECS}{secure}"
        )
    }

    pub fn clear_cookie_header(&self, request_https: bool) -> String {
        let secure = if self.secure_cookie || request_https {
            "; Secure"
        } else {
            ""
        };
        format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0{secure}")
    }
}

/// In-memory brute-force protection for `POST /api/auth/login`.
#[derive(Default)]
pub struct LoginRateLimiter {
    inner: Mutex<RateState>,
}

#[derive(Default)]
struct RateState {
    buckets: HashMap<String, ClientBucket>,
    global_failures: VecDeque<u64>,
}

#[derive(Default)]
struct ClientBucket {
    failures: VecDeque<u64>,
    blocked_until: u64,
    last_seen: u64,
}

impl LoginRateLimiter {
    /// Atomically verify rate limits and record this attempt up front.
    /// Returns `Err(retry_after)` when already throttled, or `Ok(cooldown)`
    /// where `Some(secs)` is the cooldown activated by this attempt if it fails.
    pub fn begin_attempt(
        &self,
        client_key: &str,
        now: u64,
    ) -> std::result::Result<Option<u64>, u64> {
        let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        prune_deque(&mut st.global_failures, now, GLOBAL_RATE_WINDOW_SECS);
        if st.global_failures.len() >= GLOBAL_RATE_LIMIT {
            let oldest = st.global_failures.front().copied().unwrap_or(now);
            let wait = oldest
                .saturating_add(GLOBAL_RATE_WINDOW_SECS)
                .saturating_sub(now)
                .max(1);
            return Err(wait);
        }
        if let Some(bucket) = st.buckets.get_mut(client_key) {
            prune_deque(&mut bucket.failures, now, RATE_WINDOW_SECS);
            if bucket.blocked_until > now {
                return Err(bucket.blocked_until - now);
            }
        }

        // Charge upfront before expensive password hashing begins.
        st.global_failures.push_back(now);
        if !st.buckets.contains_key(client_key) && st.buckets.len() >= MAX_RATE_BUCKETS {
            // Evict expired buckets first; if still full, drop the least-recently seen.
            st.buckets.retain(|_, b| {
                b.blocked_until > now || now.saturating_sub(b.last_seen) < RATE_WINDOW_SECS
            });
            if st.buckets.len() >= MAX_RATE_BUCKETS {
                if let Some(evict) = st
                    .buckets
                    .iter()
                    .min_by_key(|(_, b)| b.last_seen)
                    .map(|(k, _)| k.clone())
                {
                    st.buckets.remove(&evict);
                }
            }
        }

        let bucket = st.buckets.entry(client_key.to_string()).or_default();
        prune_deque(&mut bucket.failures, now, RATE_WINDOW_SECS);
        bucket.failures.push_back(now);
        bucket.last_seen = now;

        let count = bucket.failures.len();
        if count >= RATE_FREE_ATTEMPTS {
            let over = (count - RATE_FREE_ATTEMPTS).min(5) as u32;
            let cooldown = (15u64.saturating_mul(1u64 << over)).min(300);
            bucket.blocked_until = now.saturating_add(cooldown);
            return Ok(Some(cooldown));
        }
        Ok(None)
    }

    pub fn record_success(&self, client_key: &str) {
        let mut st = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        st.buckets.remove(client_key);
        let _ = st.global_failures.pop_back();
    }
}

fn prune_deque(q: &mut VecDeque<u64>, now: u64, window: u64) {
    while let Some(&ts) = q.front() {
        if now.saturating_sub(ts) >= window {
            q.pop_front();
        } else {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_auth_path(tag: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(crate::artifacts::new_run_id(tag));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("auth.json");
        (dir, path)
    }

    #[test]
    fn password_hash_and_verify_round_trip() {
        assert!(hash_password("short").is_err());
        let phc = hash_password("correct-horse-battery").unwrap();
        assert!(phc.starts_with("$argon2id$"), "{phc}");
        assert!(verify_password("correct-horse-battery", &phc));
        assert!(!verify_password("wrong-password-123", &phc));
        assert!(validate_password_hash(&phc).is_ok());
        assert!(validate_password_hash("not-a-hash").is_err());
    }

    #[test]
    fn store_round_trips_and_fails_closed_on_corruption() {
        let (dir, path) = temp_auth_path("zori-auth-store");
        assert!(load_store(&path).unwrap().is_none());

        set_password(&path, "super-secret-pass").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "auth.json must be owner-only 0600");
        }

        let first = load_store(&path).unwrap().unwrap();
        assert!(first.password_hash.is_some());
        let first_secret = first.session_secret.clone().unwrap();

        let (raw, rec) = add_token(&path, "cli").unwrap();
        assert!(raw.starts_with("zori_"));
        assert_eq!(rec.name, "cli");
        assert!(!fs::read_to_string(&path).unwrap().contains(&raw));

        assert!(revoke_sessions(&path).unwrap());
        let after_revoke = load_store(&path).unwrap().unwrap();
        assert_ne!(after_revoke.session_secret.unwrap(), first_secret);
        assert_eq!(after_revoke.tokens.len(), 1);

        let removed = revoke_token(&path, "cli").unwrap().unwrap();
        assert_eq!(removed.id, rec.id);
        assert!(load_store(&path).unwrap().unwrap().tokens.is_empty());

        // Corrupt auth.json MUST fail closed (Err), never silently disable auth.
        fs::write(&path, b"{ broken json").unwrap();
        assert!(load_store(&path).is_err());

        assert!(disable_auth(&path).unwrap());
        assert!(!disable_auth(&path).unwrap());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn session_cookie_sign_verify_expire_and_logout_revoke() {
        let (dir, path) = temp_auth_path("zori-auth-session");
        set_password(&path, "my-strong-password").unwrap();
        let auth = RuntimeAuth::load(&path, &AuthEnv::default(), true, false).unwrap();
        assert!(auth.is_enabled());
        assert!(auth.has_password());

        let t0 = 1_800_000_000u64;
        let cookie = auth.issue_session(t0).unwrap();
        assert!(auth.verify_session(&cookie, t0));
        assert!(auth.verify_session(&cookie, t0 + SESSION_TTL_SECS));
        assert!(!auth.verify_session(&cookie, t0 + SESSION_TTL_SECS + 1));

        // Tampering fails verification.
        let mut tampered = cookie.clone();
        tampered.push('x');
        assert!(!auth.verify_session(&tampered, t0));

        // Explicit logout revokes the cookie immediately AND persists across restarts.
        let t0 = now_secs();
        let live_cookie = auth.issue_session(t0).unwrap();
        let other_device = auth.issue_session(t0).unwrap();
        auth.revoke_session_cookie(&live_cookie, t0).unwrap();
        assert!(!auth.verify_session(&live_cookie, t0));
        assert!(auth.verify_session(&other_device, t0));

        // Simulate server restart: logged-out cookie stays revoked, other device stays valid.
        let restarted = RuntimeAuth::load(&path, &AuthEnv::default(), true, false).unwrap();
        assert!(
            !restarted.verify_session(&live_cookie, t0),
            "logout revocation must survive a server restart"
        );
        assert!(restarted.verify_session(&other_device, t0));

        // Corrupt auth-revoked.d entries fail closed on startup.
        let revoked_dir = revoked_dir_for(&path);
        fs::create_dir_all(&revoked_dir).unwrap();
        fs::write(revoked_dir.join("abc123"), b"broken").unwrap();
        assert!(RuntimeAuth::load(&path, &AuthEnv::default(), true, false).is_err());
        fs::remove_dir_all(&revoked_dir).unwrap();

        // The pre-release JSON revocation store is still read, and corruption
        // there also fails closed rather than resurrecting old cookies.
        fs::write(legacy_revoked_path_for(&path), b"{ broken").unwrap();
        assert!(RuntimeAuth::load(&path, &AuthEnv::default(), true, false).is_err());
        fs::remove_file(legacy_revoked_path_for(&path)).unwrap();

        // Rotating session_secret invalidates all sessions across restarts.
        let fresh = auth.issue_session(t0).unwrap();
        revoke_sessions(&path).unwrap();
        let reloaded = RuntimeAuth::load(&path, &AuthEnv::default(), true, false).unwrap();
        assert!(!reloaded.verify_session(&fresh, t0));

        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn logout_revocations_share_across_runtime_instances_and_survive_restart() {
        let (dir, path) = temp_auth_path("zori-auth-revocation-sharing");
        set_password(&path, "my-strong-password").unwrap();
        let first = RuntimeAuth::load(&path, &AuthEnv::default(), true, false).unwrap();
        let second = RuntimeAuth::load(&path, &AuthEnv::default(), true, false).unwrap();
        let t0 = now_secs();
        let cookie_a = first.issue_session(t0).unwrap();
        let cookie_b = second.issue_session(t0).unwrap();

        assert!(first.verify_session(&cookie_a, t0));
        assert!(first.verify_session(&cookie_b, t0));
        assert!(second.verify_session(&cookie_a, t0));
        assert!(second.verify_session(&cookie_b, t0));

        // Independent files make the writes additive instead of last-write-wins,
        // and verification checks the shared store so both running instances see
        // both revocations without waiting for a restart.
        first.revoke_session_cookie(&cookie_a, t0).unwrap();
        second.revoke_session_cookie(&cookie_b, t0).unwrap();
        assert!(!first.verify_session(&cookie_a, t0));
        assert!(!first.verify_session(&cookie_b, t0));
        assert!(!second.verify_session(&cookie_a, t0));
        assert!(!second.verify_session(&cookie_b, t0));
        assert_eq!(
            fs::read_dir(revoked_dir_for(&path)).unwrap().count(),
            2,
            "both independent per-nonce revocation files must exist"
        );

        let restarted = RuntimeAuth::load(&path, &AuthEnv::default(), true, false).unwrap();
        assert!(!restarted.verify_session(&cookie_a, t0));
        assert!(!restarted.verify_session(&cookie_b, t0));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn logout_revocation_write_failure_is_returned_and_can_be_retried() {
        let (dir, path) = temp_auth_path("zori-auth-revocation-write-error");
        set_password(&path, "my-strong-password").unwrap();
        let auth = RuntimeAuth::load(&path, &AuthEnv::default(), true, false).unwrap();
        let t0 = now_secs();
        let cookie = auth.issue_session(t0).unwrap();

        // A regular file where the revocation directory must be makes the durable
        // write fail portably (no dependence on chmod/root semantics).
        fs::write(revoked_dir_for(&path), b"not a directory").unwrap();
        assert!(auth.revoke_session_cookie(&cookie, t0).is_err());
        assert!(
            !auth.verify_session(&cookie, t0),
            "an uninspectable revocation store must fail closed"
        );

        fs::remove_file(revoked_dir_for(&path)).unwrap();
        auth.revoke_session_cookie(&cookie, t0).unwrap();
        assert!(!auth.verify_session(&cookie, t0));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn bearer_tokens_work_from_file_and_env() {
        let (dir, path) = temp_auth_path("zori-auth-bearer");
        let (raw, _) = add_token(&path, "automation").unwrap();
        let env = AuthEnv {
            token: Some("zori_env_override_token".into()),
            ..Default::default()
        };
        let auth = RuntimeAuth::load(&path, &env, false, false).unwrap();
        assert!(auth.is_enabled());
        assert!(!auth.has_password());
        assert_eq!(auth.token_count(), 2);
        assert!(auth.verify_bearer(&raw));
        assert!(auth.verify_bearer("zori_env_override_token"));
        assert!(!auth.verify_bearer("zori_wrong"));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn env_password_derives_restart_stable_session_secret() {
        let (dir, path) = temp_auth_path("zori-auth-env");
        let env = AuthEnv {
            password: Some("env-pass-1234".into()),
            ..Default::default()
        };
        let a = RuntimeAuth::load(&path, &env, false, false).unwrap();
        let b = RuntimeAuth::load(&path, &env, false, false).unwrap();
        let t0 = 1_800_000_000u64;
        let cookie = a.issue_session(t0).unwrap();
        assert!(b.verify_session(&cookie, t0 + 60));

        let rotated = RuntimeAuth::load(
            &path,
            &AuthEnv {
                password: Some("different-pass-5678".into()),
                ..Default::default()
            },
            false,
            false,
        )
        .unwrap();
        assert!(!rotated.verify_session(&cookie, t0 + 60));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn public_url_parses_valid_origins_and_rejects_invalid() {
        let u = PublicUrl::parse("https://Zori.Example.COM/").unwrap();
        assert!(u.is_https());
        assert_eq!(u.host(), "zori.example.com");
        assert_eq!(u.origin(), "https://zori.example.com");
        assert_eq!(u.port(), None);

        let default_port = PublicUrl::parse("https://zori.example.com:443").unwrap();
        assert_eq!(default_port.origin(), "https://zori.example.com");
        assert_eq!(default_port.port(), None);

        let custom_port = PublicUrl::parse("https://zori.example.com:8443").unwrap();
        assert_eq!(custom_port.host(), "zori.example.com");
        assert_eq!(custom_port.origin(), "https://zori.example.com:8443");
        assert_eq!(custom_port.port(), Some(8443));

        let ipv6 = PublicUrl::parse("http://[2001:db8::1]:8787").unwrap();
        assert!(!ipv6.is_https());
        assert_eq!(ipv6.host(), "2001:db8::1");
        assert_eq!(ipv6.origin(), "http://[2001:db8::1]:8787");

        for bad in [
            "zori.example.com",
            "ftp://zori.example.com",
            "https://zori.example.com/path",
            "https://user:pass@zori.example.com",
            "https://zori.example.com?x=1",
            "https://",
            "https://zori.example.com:99999",
        ] {
            assert!(PublicUrl::parse(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn rate_limiter_charges_upfront_throttles_and_refunds_on_success() {
        let limiter = LoginRateLimiter::default();
        let t0 = 1_000u64;
        for i in 0..4 {
            assert_eq!(limiter.begin_attempt("1.2.3.4", t0 + i), Ok(None));
        }
        // 5th attempt triggers initial 15s cooldown up front.
        assert_eq!(limiter.begin_attempt("1.2.3.4", t0 + 4), Ok(Some(15)));
        assert!(limiter.begin_attempt("1.2.3.4", t0 + 10).is_err());
        // Different IP is unaffected.
        assert_eq!(limiter.begin_attempt("5.6.7.8", t0 + 10), Ok(None));
        // After cooldown elapses, allowed again; success clears history and refunds global count.
        assert!(limiter.begin_attempt("1.2.3.4", t0 + 20).is_ok());
        limiter.record_success("1.2.3.4");
        assert_eq!(limiter.begin_attempt("1.2.3.4", t0 + 21), Ok(None));
    }

    #[test]
    fn cookie_and_bearer_parsers_handle_edge_cases() {
        assert_eq!(
            extract_cookie("a=1; zori_session=v1.2.3.4; b=5", SESSION_COOKIE_NAME),
            Some("v1.2.3.4")
        );
        assert_eq!(extract_cookie("zori_session=", SESSION_COOKIE_NAME), None);
        assert_eq!(extract_cookie("other=1", SESSION_COOKIE_NAME), None);

        assert_eq!(extract_bearer("Bearer zori_abc"), Some("zori_abc"));
        assert_eq!(extract_bearer("bearer   zori_abc "), Some("zori_abc"));
        assert_eq!(extract_bearer("Basic dXNlcjpwYXNz"), None);
        assert_eq!(extract_bearer("Bearer "), None);
    }
}
