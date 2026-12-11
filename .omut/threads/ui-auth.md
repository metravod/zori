---
status: active
updated: 2026-12-11
by: agy/gemini-4-neon-high
---
# Console authentication and remote HTTPS exposure

**Goal:** add simple, secure built-in authentication and reverse-proxy support to `zori ui` so operators can expose the console over HTTPS (Caddy, Cloudflare Tunnel, nginx) without relying on Tailscale.

**Where we got:** implemented on branch `feature/ui-auth` (off `v0.6.0` `a7595be`):
- Core auth store & crypto in [src/auth.rs](../../src/auth.rs): `~/.zori/auth.json` (`0600`, atomic writes, fail-closed on parse errors), Argon2id password hashing (`argon2`), HMAC-SHA256 30-day session cookies (survive restarts and one-click self-updates), SHA-256 Bearer tokens (`zori_...`) with constant-time comparison (`subtle`), `PublicUrl` origin parsing, and bounded per-IP + global login rate limiting.
- CLI in [src/main.rs](../../src/main.rs): `zori auth set-password [--password-stdin]`, `status`, `revoke`, `disable`, `token create|list|revoke`; `zori ui --public-url <URL>` (repeatable / `ZORI_PUBLIC_URL`), `--trust-proxy` (`ZORI_TRUST_PROXY=1`), and `--no-auth` escape hatch.
- Server & boundary guard in [src/ui/auth.rs](../../src/ui/auth.rs), [src/ui/guard.rs](../../src/ui/guard.rs), [src/ui/router.rs](../../src/ui/router.rs): fail-safe startup check refusing non-loopback `--bind` or `--public-url` without auth (unless `--no-auth`), `/api/auth/{status,login,logout}` endpoints with bounded Argon2id concurrency and logout cookie revocation, auth enforcement across all other `/api/*` routes (including SSE `/events`), hardened `Host`/`Origin` (including `PUT`/`DELETE` + scheme-exact public origins) + `Sec-Fetch-Site: cross-site` + baseline security headers (`X-Frame-Options: DENY`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cache-Control: no-store` on `/api/*`).
- Web UI in [web/auth.js](../../web/auth.js), [web/store.js](../../web/store.js), [web/app.js](../../web/app.js), [web/phone.js](../../web/phone.js), [web/styles.css](../../web/styles.css): dark-graphite login gate with password-manager / FaceID autofill form semantics, automatic 401 and SSE expiry drop-back to login, and Sign out actions on desktop and phone.
- Docs in [docs/guide.md](../../docs/guide.md#console-authentication-and-remote-access) and [README.md](../../README.md) with Caddy, Cloudflare Tunnel, and nginx SSE recipes.

**Next step:** merge `feature/ui-auth` into `main` (and release), then run a live browser + phone pass behind Caddy or Cloudflare Tunnel (`zori auth set-password` + `zori ui --public-url https://... --trust-proxy`).
