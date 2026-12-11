use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::http::header::{AUTHORIZATION, COOKIE, RETRY_AFTER, SET_COOKIE, WWW_AUTHENTICATE};
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;

use super::*;
use crate::auth::{
    extract_bearer, extract_cookie, now_secs, RuntimeAuth, VerifyBusy, SESSION_COOKIE_NAME,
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

/// Auth enforcement middleware: runs inside `boundary_guard`, before every
/// handler. When auth is disabled (loopback local-first default), passes every
/// request straight through. When enabled, keeps only static UI assets and
/// `/api/auth/{status,login,logout}` public, and requires a valid session
/// cookie or Bearer token on every other route (including SSE streams).
pub(super) async fn auth_guard(
    State(state): State<Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    if !state.auth.is_enabled() {
        return next.run(req).await;
    }
    if is_public_route(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    if is_authenticated(&state.auth, req.headers()) {
        return next.run(req).await;
    }
    unauthorized("authentication required")
}

fn is_public_route(method: &Method, path: &str) -> bool {
    ((*method == Method::GET || *method == Method::HEAD)
        && (path == "/" || path.starts_with("/web/")))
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

/// `POST /api/auth/login`: verifies the password with Argon2id (bounded
/// concurrency + per-IP/global rate limit) and sets an HttpOnly session cookie.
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
    if let Err(retry_after) = state.auth.check_login_rate(&client, now) {
        return rate_limited(retry_after);
    }

    match state.auth.verify_password_async(body.password).await {
        Err(VerifyBusy) => rate_limited(2),
        Ok(false) => {
            let cooldown = state.auth.record_login_failure(&client, now);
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
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "invalid password" })),
            )
                .into_response()
        }
        Ok(true) => {
            state.auth.record_login_success(&client);
            let token = match state.auth.issue_session(now) {
                Ok(t) => t,
                Err(e) => {
                    return ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
                        .into_response();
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
    }
}

/// `POST /api/auth/logout`: revokes the caller's current session cookie in
/// memory and clears it in the browser.
pub(super) async fn auth_logout(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    let now = now_secs();
    for raw in headers.get_all(COOKIE) {
        if let Ok(text) = raw.to_str() {
            if let Some(val) = extract_cookie(text, SESSION_COOKIE_NAME) {
                state.auth.revoke_session_cookie(val, now);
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
        .and_then(|v| v.split(',').next())
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
}

/// Resolve the client key for login rate limiting.
/// Without `--trust-proxy`, always uses the TCP peer IP (never spoofable
/// headers). With `--trust-proxy`, prefers `CF-Connecting-IP`, then the
/// right-most valid IP in `X-Forwarded-For` (appended by the immediate trusted
/// proxy, preventing left-side spoofing), then `X-Real-IP`.
pub(super) fn client_ip(headers: &HeaderMap, extensions: &Extensions, trust_proxy: bool) -> String {
    if trust_proxy {
        if let Some(ip) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_ip)
        {
            return ip.to_string();
        }
        if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
            if let Some(ip) = xff.rsplit(',').find_map(parse_ip) {
                return ip.to_string();
            }
        }
        if let Some(ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_ip)
        {
            return ip.to_string();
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

/// Fail-safe startup policy: refuse to expose `zori ui` beyond loopback
/// (`--public-url` or non-loopback `--bind`) unless authentication is active or
/// `--no-auth` was passed explicitly.
pub(super) fn validate_exposure_policy(
    bind: SocketAddr,
    public_urls: &[crate::auth::PublicUrl],
    auth_enabled: bool,
    no_auth: bool,
) -> anyhow::Result<()> {
    if auth_enabled || no_auth {
        return Ok(());
    }
    if !public_urls.is_empty() || !bind.ip().is_loopback() {
        anyhow::bail!(
            "refusing to expose zori ui without authentication.\n\
             Set a console password first:\n  zori auth set-password\n\
             Or set ZORI_AUTH_PASSWORD / ZORI_AUTH_TOKEN, or pass --no-auth if you are on a private network (LAN/Tailscale)."
        );
    }
    Ok(())
}
