# Security policy

## Reporting a vulnerability

Please **do not open a public issue** for a security problem. Email
**arttrek42@gmail.com** instead. Use a subject line starting with
`[zori security]`, and include:

* the zori version (`zori --version`) and platform;
* what an attacker can do, and under which setup (local only, `--public-url`
  behind a proxy, `--no-auth`, …);
* steps to reproduce or a proof of concept;
* any suggested fix, if you have one.

We aim to acknowledge reports within a week. Once a fix is ready, we coordinate
disclosure with you: the fix ships in a release, and the release notes credit
you unless you prefer otherwise.

## Supported versions

Security fixes go into the latest release only. Upgrade with `zori update`
(or `brew upgrade metravod/tap/zori`) before reporting, if you can.

## Scope

zori runs local CLI agents with your own permissions, so it matters where its
security boundaries are and where they deliberately are not.

**In scope** — please report:

* bypassing console authentication, session or Bearer-token checks, or the
  login rate limiting;
* a request from another origin or host that changes state despite the
  Host/Origin guard (DNS rebinding, CSRF);
* a per-node agent token (`zori_node_*`) reaching operator-only endpoints,
  another run, or scopes it was not granted;
* `zori gc`, worktree or Crew operations deleting or rewriting anything outside
  zori's own namespaces (the run directory, `zori/<run-id>/*` branches,
  zori-owned worktrees and caches), or touching the user's Git index or
  branches without an explicit operator action;
* `zori update` or the console's one-click update installing a binary that
  does not match the release's `SHA256SUMS`;
* secrets (`ZORI_AUTH_*`, session keys, tokens) leaking to agent processes,
  logs, run artifacts or API responses.

**Out of scope** — documented behavior, not vulnerabilities:

* actions an agent takes with the permissions you gave it. Agents run in
  `bypass` mode by default; use `permission_mode` to narrow them;
* access to the local API when console authentication is disabled. With auth
  off, any local process can call the operator API by design, and agent tokens
  are a credential boundary, not a sandbox;
* flows, skills, harness definitions or check commands you chose to run;
* vulnerabilities in the agent CLIs themselves. Report those to their vendors.

See [Security and remote access](docs/remote-access.md) for the safety model
and how to expose the console safely.
