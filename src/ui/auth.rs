use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::http::header::{AUTHORIZATION, COOKIE, RETRY_AFTER, SET_COOKIE, WWW_AUTHENTICATE};
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;

use super::*;
use crate::auth::{
    extract_bearer, extract_cookie, now_secs, LoginThrottle, RuntimeAuth, SESSION_COOKIE_NAME,
};

#[derive(Serialize)]
pub(super) struct AuthStatus {
    enabled: bool,
    authenticated: bool,
    has_password: bool,
}

#[derive(Deserialize)]
pub(super) struct LoginReq {
    password: String,
}

/// Authenticated caller identity attached to request extensions.
#[derive(Debug, Clone)]
pub(super) enum CallerIdentity {
    Operator,
    Agent(crate::control::AgentClaims),
}

/// Auth enforcement middleware: runs inside `boundary_guard`, before every
/// handler. Ephemeral per-node agent tokens (`zori_node_*`) are always
/// verified and strictly scoped to their own run and permitted endpoints — even
/// when console auth is disabled — so agents never silently inherit admin
/// access. For human callers, when auth is disabled (loopback local-first
/// default), passes every request straight through; when enabled, keeps only
/// static UI assets and `/api/auth/{status,login,logout}` public, and requires
/// a valid session cookie or operator Bearer token on every other route.
pub(super) async fn auth_guard(
    State(state): State<Arc<AppState>>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let bearer = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_bearer)
        .map(str::to_owned);
    if let Some(token) = bearer {
        if crate::control::is_agent_token(&token) {
            let Some(claims) = state.agent_tokens.verify(&token) else {
                return unauthorized("invalid or expired agent token");
            };
            if !crate::control::agent_route_allowed(
                req.method().as_str(),
                req.uri().path(),
                &claims,
            ) {
                return forbidden("agent token is not permitted to access this endpoint");
            }
            req.extensions_mut()
                .insert(crate::control::AgentTokenDigest(
                    crate::control::token_digest(&token),
                ));
            req.extensions_mut().insert(CallerIdentity::Agent(claims));
            return next.run(req).await;
        }
    }
    if !state.auth.is_enabled() {
        req.extensions_mut().insert(CallerIdentity::Operator);
        return next.run(req).await;
    }
    if is_public_route(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    if is_authenticated(&state.auth, req.headers()) {
        req.extensions_mut().insert(CallerIdentity::Operator);
        return next.run(req).await;
    }
    unauthorized("authentication required")
}

fn is_public_route(method: &Method, path: &str) -> bool {
    ((*method == Method::GET || *method == Method::HEAD)
        && (matches!(path, "/" | "/favicon.ico" | "/manifest.webmanifest")
            || path.starts_with("/web/")))
        || (*method == Method::GET && path == "/api/auth/status")
        || (*method == Method::POST && matches!(path, "/api/auth/login" | "/api/auth/logout"))
}

pub(super) fn is_authenticated(auth: &RuntimeAuth, headers: &HeaderMap) -> bool {
    if !auth.is_enabled() {
        return true;
    }
    if let Some(auth_val) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        if let Some(token) = extract_bearer(auth_val) {
            if auth.verify_bearer(token) {
                return true;
            }
        }
    }
    let now = now_secs();
    for raw in headers.get_all(COOKIE) {
        if let Ok(text) = raw.to_str() {
            if let Some(val) = extract_cookie(text, SESSION_COOKIE_NAME) {
                if auth.verify_session(val, now) {
                    return true;
                }
            }
        }
    }
    false
}

/// `GET /api/agent/whoami`: returns the authenticated caller's live identity
/// and scoped capabilities (for agents running inside a node).
pub(super) async fn agent_whoami(extensions: Extensions) -> axum::response::Response {
    match extensions.get::<CallerIdentity>() {
        Some(CallerIdentity::Agent(claims)) => Json(json!({
            "kind": "agent",
            "run_id": claims.run_id,
            "node_id": claims.node_id,
            "scopes": claims.scopes,
            "depth": claims.depth,
            "invocation_id": claims.invocation_id,
        }))
        .into_response(),
        Some(CallerIdentity::Operator) => Json(json!({
            "kind": "operator",
        }))
        .into_response(),
        None => unauthorized("authentication required"),
    }
}

/// `GET /api/auth/status`: reports whether auth is enabled, whether this
/// caller is currently authenticated, and whether password login is available.
pub(super) async fn auth_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Json<AuthStatus> {
    let enabled = state.auth.is_enabled();
    Json(AuthStatus {
        enabled,
        authenticated: !enabled || is_authenticated(&state.auth, &headers),
        has_password: state.auth.has_password(),
    })
}

/// `POST /api/auth/login`: checks rate limits and charges the attempt UP FRONT
/// before running Argon2id (so aborting TCP connections mid-hash cannot evade
/// throttling or exhaust CPU), then sets an HttpOnly session cookie on match.
pub(super) async fn auth_login(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    extensions: Extensions,
    Json(body): Json<LoginReq>,
) -> axum::response::Response {
    if !state.auth.is_enabled() {
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "enabled": false })),
        )
            .into_response();
    }
    if !state.auth.has_password() {
        return ApiError(
            StatusCode::BAD_REQUEST,
            "password sign-in is disabled; authenticate with an Authorization: Bearer token".into(),
        )
        .into_response();
    }

    let now = now_secs();
    let client = client_ip(&headers, &extensions, state.auth.trust_proxy());
    let slot = match state.auth.begin_login_attempt(&client, now) {
        Ok(slot) => slot,
        Err(LoginThrottle::Busy) => return rate_limited(2),
        Err(LoginThrottle::RateLimited(retry_after)) => return rate_limited(retry_after),
    };
    let cooldown = slot.cooldown_if_failed;

    if !state
        .auth
        .verify_password_with_slot(body.password, slot)
        .await
    {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Some(wait) = cooldown {
            return (
                StatusCode::UNAUTHORIZED,
                [(
                    RETRY_AFTER,
                    HeaderValue::from_str(&wait.to_string())
                        .unwrap_or_else(|_| HeaderValue::from_static("15")),
                )],
                Json(json!({
                    "error": format!("invalid password — too many attempts, try again in {wait}s"),
                    "retry_after": wait,
                })),
            )
                .into_response();
        }
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid password" })),
        )
            .into_response();
    }

    state.auth.record_login_success(&client);
    let token = match state.auth.issue_session(now) {
        Ok(t) => t,
        Err(e) => {
            return ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")).into_response();
        }
    };
    let cookie = state
        .auth
        .set_cookie_header(&token, request_is_https(&headers, state.auth.trust_proxy()));
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(SET_COOKIE, val);
    }
    resp
}

/// `POST /api/auth/logout`: durably revokes the caller's current session
/// cookie (`~/.zori/auth-revoked.d/<nonce>`, visible to other zori instances
/// and across restarts) and clears the cookie in the browser. If persistence
/// fails, returns 500 without claiming that the session was revoked.
pub(super) async fn auth_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let now = now_secs();
    for raw in headers.get_all(COOKIE) {
        if let Ok(text) = raw.to_str() {
            if let Some(val) = extract_cookie(text, SESSION_COOKIE_NAME) {
                if let Err(e) = state.auth.revoke_session_cookie(val, now) {
                    return ApiError(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("could not persist session revocation: {e:#}"),
                    )
                    .into_response();
                }
            }
        }
    }
    let clear = state
        .auth
        .clear_cookie_header(request_is_https(&headers, state.auth.trust_proxy()));
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&clear) {
        resp.headers_mut().append(SET_COOKIE, val);
    }
    resp
}

fn unauthorized(msg: &str) -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        [(
            WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"zori\""),
        )],
        Json(json!({ "error": msg })),
    )
        .into_response()
}

fn forbidden(msg: &str) -> axum::response::Response {
    (StatusCode::FORBIDDEN, Json(json!({ "error": msg }))).into_response()
}

fn rate_limited(retry_after: u64) -> axum::response::Response {
    let secs = retry_after.max(1);
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(
            RETRY_AFTER,
            HeaderValue::from_str(&secs.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("15")),
        )],
        Json(json!({
            "error": format!("too many failed sign-in attempts — try again in {secs}s"),
            "retry_after": secs,
        })),
    )
        .into_response()
}

fn request_is_https(headers: &HeaderMap, trust_proxy: bool) -> bool {
    if !trust_proxy {
        return false;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
}

/// Resolve the client key for login rate limiting.
/// Without `--trust-proxy`, always uses the TCP peer IP (never spoofable
/// headers). With `--trust-proxy`, reads ONLY the right-most valid IP in
/// `X-Forwarded-For` (appended by the immediate trusted proxy: Caddy, nginx,
/// or Cloudflare Tunnel) and falls back to the TCP peer IP. Non-standard
/// headers like `CF-Connecting-IP` and `X-Real-IP` are ignored so clients
/// behind Caddy or nginx cannot spoof arbitrary per-IP buckets.
pub(super) fn client_ip(headers: &HeaderMap, extensions: &Extensions, trust_proxy: bool) -> String {
    if trust_proxy {
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(ip) = xff.rsplit(',').find_map(parse_ip) {
                return ip.to_string();
            }
        }
    }
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0.ip().to_string())
        .unwrap_or_else(|| "local".to_string())
}

fn parse_ip(raw: &str) -> Option<IpAddr> {
    raw.trim().parse::<IpAddr>().ok()
}

fn is_loopback_host(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "::1")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Fail-safe startup policy:
/// 1. Refuse to expose `zori ui` beyond loopback (`--public-url` or
///    non-loopback `--bind`) unless authentication is active or `--no-auth`
///    was passed explicitly.
/// 2. Refuse to serve authenticated credentials over plain HTTP on a
///    non-loopback interface or non-loopback `http://` `--public-url` unless
///    `--allow-insecure-http` was passed explicitly (e.g. Tailscale/WireGuard).
pub(super) fn validate_exposure_policy(
    bind: SocketAddr,
    public_urls: &[crate::auth::PublicUrl],
    auth_enabled: bool,
    no_auth: bool,
    allow_insecure_http: bool,
) -> anyhow::Result<()> {
    if !auth_enabled && !no_auth && (!public_urls.is_empty() || !bind.ip().is_loopback()) {
        anyhow::bail!(
            "refusing to expose zori ui without authentication.\n\
             Set a console password first:\n  zori auth set-password\n\
             Or set ZORI_AUTH_PASSWORD / ZORI_AUTH_TOKEN, or pass --no-auth if you are on a private network (LAN/Tailscale)."
        );
    }
    if auth_enabled && !allow_insecure_http {
        let non_loopback_bind = !bind.ip().is_loopback();
        let plain_http_public = public_urls
            .iter()
            .any(|u| !u.is_https() && !is_loopback_host(u.host()));
        if non_loopback_bind || plain_http_public {
            anyhow::bail!(
                "refusing to serve authenticated console over plain HTTP on a non-loopback interface or http:// --public-url.\n\
                 Bind to loopback behind an HTTPS reverse proxy or tunnel instead:\n  \
                 zori ui --bind 127.0.0.1:8787 --public-url https://zori.example.com --trust-proxy\n\
                 Or pass --allow-insecure-http if the transport itself is encrypted (e.g. Tailscale / WireGuard / private network)."
            );
        }
    }
    Ok(())
}
