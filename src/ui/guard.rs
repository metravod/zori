use axum::http::header::{HeaderName, HeaderValue, CACHE_CONTROL};

use super::*;
use crate::auth::PublicUrl;

/// Review F10: the `Host`/`Origin` values this console accepts. Even when
/// authentication is configured, checking `Host`, `Origin`, and
/// `Sec-Fetch-Site` prevents DNS rebinding and cross-site state changes
/// without breaking non-browser clients (curl, CLI) that omit `Origin`.
///
/// Built once from the bound [`SocketAddr`] and any configured `--public-url`
/// origins: a loopback bind accepts loopback names (any port); a concrete
/// non-loopback bind adds that IP; each `--public-url` adds its host (for
/// `Host`) and exact scheme+host+port origin (for `Origin`). An unspecified
/// wildcard bind (`0.0.0.0`, `::`) never widens `Host`.
#[derive(Clone, Debug)]
pub(super) struct AllowedHosts {
    /// Lowercased local host names (loopback + concrete bound IP), port stripped.
    local_names: Vec<String>,
    /// Explicitly configured public origins (`--public-url` / `ZORI_PUBLIC_URL`).
    public_urls: Vec<PublicUrl>,
}

const LOOPBACK_NAMES: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

const X_CONTENT_TYPE_OPTIONS: HeaderName = HeaderName::from_static("x-content-type-options");
const X_FRAME_OPTIONS: HeaderName = HeaderName::from_static("x-frame-options");
const REFERRER_POLICY: HeaderName = HeaderName::from_static("referrer-policy");
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

impl AllowedHosts {
    /// Derive the allow-set from what the server actually bound. Loopback
    /// names are always in the set; a concrete non-loopback bind adds its own
    /// address.
    #[cfg(test)]
    pub(super) fn for_bind(bind: SocketAddr) -> Self {
        Self::for_bind_and_public(bind, &[])
    }

    /// Derive the allow-set from the bound socket plus any configured
    /// `--public-url` origins.
    pub(super) fn for_bind_and_public(bind: SocketAddr, public_urls: &[PublicUrl]) -> Self {
        let mut local_names: Vec<String> = LOOPBACK_NAMES.iter().map(|s| s.to_string()).collect();
        if !bind.ip().is_unspecified() {
            local_names.push(bind.ip().to_string());
        }
        local_names.sort();
        local_names.dedup();
        AllowedHosts {
            local_names,
            public_urls: public_urls.to_vec(),
        }
    }

    /// Test a raw `Host` header value ("127.0.0.1:8787", "[::1]:9000", "zori.example.com", …).
    pub(super) fn allows_host(&self, host: &str) -> bool {
        let norm = normalize_host(host);
        if norm.is_empty() {
            return false;
        }
        self.local_names.iter().any(|n| n == &norm)
            || self.public_urls.iter().any(|u| u.host() == norm)
    }

    /// Test a raw `Origin` header value ("http://127.0.0.1:8787", "https://zori.example.com").
    /// Called on state-changing requests (`POST`, `PUT`, `PATCH`, `DELETE`).
    /// `null` (sandboxed/file contexts) is foreign and fails. Public URLs match
    /// scheme + host + canonical port so an `https://` public origin rejects
    /// downgraded `http://` origins.
    pub(super) fn allows_origin(&self, origin: &str) -> bool {
        let Some((scheme, rest)) = origin.split_once("://") else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return false;
        }
        let authority = rest.split('/').next().unwrap_or("");
        let host = normalize_host(authority);
        if self.local_names.iter().any(|n| n == &host) {
            return true;
        }
        if let Ok(parsed) = PublicUrl::parse(origin) {
            return self
                .public_urls
                .iter()
                .any(|u| u.origin() == parsed.origin());
        }
        false
    }
}

/// Lowercase a host token and strip its port. Handles the bracketed IPv6
/// forms browsers actually send (`[::1]:8787`); an unbracketed multi-colon
/// value is a bare IPv6 literal and has no port to strip.
pub(super) fn normalize_host(value: &str) -> String {
    let v = value.trim();
    let (name, maybe_port) = match v.rsplit_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (v, None),
    };
    let bracketed = v.starts_with('[');
    let strip = match maybe_port {
        Some(p) => {
            (bracketed && name.ends_with(']') || !bracketed && !name.contains(':'))
                && p.parse::<u16>().is_ok()
        }
        None => false,
    };
    let name = if strip { name } else { v };
    name.trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

/// Review F10: outermost layer on every route. A `Host` we did not derive
/// from the bind or `--public-url` is a 400 (rebinding / misconfigured proxy);
/// a foreign `Origin` or `Sec-Fetch-Site: cross-site` on a state-changing
/// request (`POST`, `PUT`, `PATCH`, `DELETE`) is a 403. Reads are never
/// Origin-checked, so SSE (`GET /api/runs/:id/events`) and normal navigation
/// are unaffected. Also stamps baseline security headers on every response.
pub(super) async fn boundary_guard(
    State(state): State<std::sync::Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let is_api = req.uri().path().starts_with("/api/");
    let host = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    match host {
        Some(h) if state.allowed_hosts.allows_host(&h) => {}
        Some(_) => {
            return with_security_headers(deny(StatusCode::BAD_REQUEST, "Host not allowed"), is_api)
        }
        None => {
            return with_security_headers(
                deny(StatusCode::BAD_REQUEST, "missing Host header"),
                is_api,
            )
        }
    }
    if matches!(
        *req.method(),
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    ) {
        if let Some(origin) = req.headers().get(ORIGIN).and_then(|v| v.to_str().ok()) {
            if !state.allowed_hosts.allows_origin(origin) {
                return with_security_headers(
                    deny(StatusCode::FORBIDDEN, "Origin not allowed"),
                    is_api,
                );
            }
        }
        if let Some(site) = req
            .headers()
            .get(&SEC_FETCH_SITE)
            .and_then(|v| v.to_str().ok())
        {
            if site.trim().eq_ignore_ascii_case("cross-site") {
                return with_security_headers(
                    deny(StatusCode::FORBIDDEN, "Cross-site request not allowed"),
                    is_api,
                );
            }
        }
    }
    let response = tokio::select! {
        biased;
        _ = state.shutdown.fired() => deny(StatusCode::SERVICE_UNAVAILABLE, "console is shutting down"),
        response = next.run(req) => response,
    };
    with_security_headers(response, is_api)
}

fn with_security_headers(
    mut resp: axum::response::Response,
    is_api: bool,
) -> axum::response::Response {
    let headers = resp.headers_mut();
    headers
        .entry(X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(X_FRAME_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("DENY"));
    headers
        .entry(REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("no-referrer"));
    if is_api {
        headers
            .entry(CACHE_CONTROL)
            .or_insert_with(|| HeaderValue::from_static("no-store"));
    }
    resp
}

/// Plain-text rejection with a short reason, per the review: the body must
/// say *why* (a bad Host is a misconfiguration, not a mystery 400).
fn deny(status: StatusCode, reason: &'static str) -> axum::response::Response {
    (
        status,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        reason,
    )
        .into_response()
}
