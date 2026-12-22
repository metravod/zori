# Security and remote access

## The default safety model

To report a vulnerability, see [SECURITY.md](../SECURITY.md).

The console binds to loopback (`127.0.0.1`) with no authentication by default for local-first ergonomics, and **refuses to bind a non-loopback address or accept `--public-url` without auth** unless you pass `--no-auth`. Agents run with their permission prompts bypassed by default, because a headless agent cannot answer one; use `permission_mode` (`plan`, `accept-edits`, `default`) per flow or per task when you want a narrower sandbox (see [Harnesses › Permission modes](harnesses.md#permission-modes)). Run flows and skills whose commands you are willing to grant that.

Per-node agent tokens are a credential boundary, not a sandbox — see [Runtime CLI › Agent commands & scoped tokens](cli.md#agent-commands--scoped-tokens).

## Console authentication and remote access

Because the console can launch local CLI agents, keep it on `127.0.0.1` without
auth, or enable built-in authentication and terminate HTTPS in front of it:

```bash
# 1. Store an Argon2id password hash + session signing key in ~/.zori/auth.json (0600)
zori auth set-password

# 2. Start the console on loopback, allowing your HTTPS public origin
zori ui --public-url https://zori.example.com --trust-proxy
```

Once auth is configured (in `~/.zori/auth.json` or via env), **every** `/api/*`
endpoint — including SSE streams (`/api/runs/:id/events`) and loopback calls
from a local reverse proxy — requires either a signed `HttpOnly; SameSite=Lax`
session cookie (valid 30 days, survives restarts and one-click updates; explicit
logout revocations are persisted as per-session files in `~/.zori/auth-revoked.d/`) or an
`Authorization: Bearer <token>` header. Login attempts are charged up front
before Argon2id verification runs, bounded by concurrency and progressive
per-IP + global rate limiting. `ZORI_AUTH_*` secret env vars are scrubbed from
all spawned agents, `check:` commands and helper CLIs.

Serving authenticated credentials over plain HTTP on a non-loopback `--bind` or
non-loopback `http://` `--public-url` is refused by default; keep `--bind` on
`127.0.0.1` behind HTTPS, or pass `--allow-insecure-http`
(`ZORI_ALLOW_INSECURE_HTTP=1`) when the link itself is encrypted (e.g.
Tailscale/WireGuard). `--trust-proxy` reads only the right-most
`X-Forwarded-For` address appended by your reverse proxy (ignoring client-set
`CF-Connecting-IP` / `X-Real-IP`).

**Auth CLI & environment overrides:**

```bash
zori auth set-password [--password-stdin]   # set/change password & revoke browser sessions
zori auth status                            # show active auth state (never prints secrets)
zori auth revoke                            # rotate session key (sign out all browsers)
zori auth disable                           # remove ~/.zori/auth.json
zori auth token create <name>               # generate a Bearer token (printed once)
zori auth token list                        # list token ids, names, timestamps
zori auth token revoke <id-or-name>         # revoke a Bearer token
```

For headless or systemd deployments, environment variables override the file:
`ZORI_AUTH_PASSWORD_HASH` (Argon2id PHC string), `ZORI_AUTH_PASSWORD`,
`ZORI_AUTH_TOKEN`, `ZORI_AUTH_SESSION_SECRET`, `ZORI_PUBLIC_URL`
(comma-separated), and `ZORI_TRUST_PROXY=1`.

**HTTPS reverse proxy / tunnel recipes:**

- **Caddy** (VPS + domain — automatic Let's Encrypt HTTPS, SSE streaming works out of the box):
  ```caddyfile
  zori.example.com {
      reverse_proxy 127.0.0.1:8787 {
          flush_interval -1
      }
  }
  ```
- **Cloudflare Tunnel** (home server / behind NAT — no open ports, instant HTTPS):
  ```bash
  # Point your tunnel hostname (e.g. zori.example.com) to http://127.0.0.1:8787
  cloudflared tunnel run <tunnel-name>
  zori ui --public-url https://zori.example.com --trust-proxy
  ```
- **nginx** (disable buffering so live SSE snapshots stream immediately):
  ```nginx
  location / {
      proxy_pass http://127.0.0.1:8787;
      proxy_http_version 1.1;
      proxy_set_header Host $host;
      proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
      proxy_set_header X-Forwarded-Proto $scheme;
      proxy_buffering off;
      proxy_cache off;
      proxy_read_timeout 3600s;
  }
  ```

## Private networks

On a private encrypted network (Tailscale / WireGuard) you can bind directly: `zori ui --bind 100.x.y.z:8787 --allow-insecure-http` with auth enabled, or `--no-auth` to opt out.
