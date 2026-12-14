---
status: active
updated: 2026-12-14
by: agy/gemini-4-neon-high
---
# Self-organizing agent teams — Stage 1 (Runtime CLI), Stage 2 (Team Context), and diamond-DAG patch fix

**Goal:** Follow [plans.md](/srv/dev/plans.md) toward self-organizing agent workflows (`Coddy → Claude review → Coddy fix → Claude approve`), starting with the three foundational blocks:
1. **Stage 1 — Runtime CLI & scoped agent auth** (both human terminal control and in-node agent self-inspection).
2. **Stage 2 — Situational Team Context + built-in `zori-team` skill** (ready for Derby A/B comparison).
3. **Pre-requisite for Stages 3–4 — Fix diamond-DAG `patch-conflict`** so read-only review nodes and multi-branch joins never collide on `git apply`.

**Implemented on branch `feature/runtime-cli-team-context` (worktree `/srv/dev/zori-worktrees/runtime-cli`, off `origin/main` `8554da6` / `v0.6.2`):**

- **Control discovery & scoped per-node agent tokens ([src/control.rs](../../src/control.rs), [src/ui/router.rs](../../src/ui/router.rs), [src/ui/auth.rs](../../src/ui/auth.rs), [src/ui/state.rs](../../src/ui/state.rs), [src/runner/run.rs](../../src/runner/run.rs)):**
  - `zori ui` writes `<runs_root>/.zori-control.json` (`0600`, PID-checked, removed on graceful shutdown before exit/restart).
  - Spawned attempts always get `ZORI_RUN_ID` and `ZORI_NODE_ID`, plus under `zori ui` receive `ZORI_ENDPOINT` and an ephemeral 256-bit `zori_node_*` Bearer token (`ZORI_TOKEN`) held by an RAII drop guard (revoked immediately on finish/stop/panic). Outer `ZORI_TOKEN`/`ZORI_ENDPOINT` are scrubbed before child env injection.
  - `auth_guard` validates `zori_node_*` tokens even when console auth is disabled, restricting them strictly to `/api/agent/whoami`, their own run's read routes (`/api/runs/:id{,/flow,/events,/transcript/:node}`), and read-only catalog routes (`/api/{fleet,skills,harnesses,catalog}`), returning `403` on other runs/admin/mutation endpoints and `401` once revoked.
- **Runtime CLI ([src/cli_runtime.rs](../../src/cli_runtime.rs), [src/main.rs](../../src/main.rs)):**
  - Operator commands: `zori runs [list|show|watch|stop]`, `zori wait <run> [node] [--timeout]`, `zori node list|inspect|output|logs|stop|steer|rerun|answer|add`, all supporting `--json`, `--endpoint`/`ZORI_ENDPOINT`, `--token`/`ZORI_TOKEN`/`ZORI_AUTH_TOKEN`, `.zori-control.json` discovery, SSE streaming via `ureq`, and disk fallback (`state.json`/`manifest.json`) for read-only commands.
  - Agent commands: `zori whoami`, `zori team`, `zori context`, `zori output <node>`, `zori fleet` (all `--json`-capable).
- **Situational Team Context + `zori-team` skill ([src/team.rs](../../src/team.rs), [skills/zori-team.md](../../skills/zori-team.md), [src/config.rs](../../src/config.rs), [src/skills.rs](../../src/skills.rs), [src/runner/run.rs](../../src/runner/run.rs)):**
  - Flow/task `team_context: Option<bool>` (auto-enabled when `zori-team` skill is attached unless `team_context: false`; skipped on `prompt` and blind `derby` nodes).
  - Injects `# Zori team context` (goal, identity, colleagues with `upstream`/`peer`/`downstream` relations and live statuses, responsibilities, CLI actions).
- **Diamond-DAG `patch-conflict` fix ([src/runner/worktree.rs](../../src/runner/worktree.rs), [src/runner/paths.rs](../../src/runner/paths.rs), [src/runner/run.rs](../../src/runner/run.rs)):**
  - Records post-dependency Git tree (`post-deps.tree`) right after `apply_dependencies()` and captures per-node incremental `delta.patch` alongside cumulative `result.patch`.
  - Collects transitive upstream `Done` ancestors in topological post-order (preserving declared `depends_on` order) so each ancestor's `delta.patch` applies once, read-only reviewers emit empty `delta.patch`, and legacy fallback patches already present in the tree are skipped cleanly.

**Review hardening (2026-12-13, devin/swe-2.1-medium):**
- Team Context goal now uses effective runtime inputs (`--input` overrides) in prompt injection, live `zori context`, and offline fallback; live context is served by scoped `GET /api/runs/:id/team-context/:node`.
- Headless runs snapshot their effective `flow.yml`; manifest task entries carry `depends_on`, so offline `zori context`/`zori team` preserve upstream/downstream relations after the original flow disappears.
- Agent-token revocation is re-checked inside long-lived SSE responses and closes those streams; regression covered in `agent_token_enforces_run_scope_and_revokes_on_drop`.
- Live/offline `zori fleet` JSON shapes are aligned (`huskies` + `builtin_huskies`), and guide documentation now states both the credential-vs-sandbox boundary and the all-or-nothing legacy cumulative-patch fallback.

**Release (2026-12-13, devin/swe-2.1-medium):** integrated onto `main` as `ac4ab17` + `e76f274`, added deterministic aborted-login rate-limit regression coverage (`edf31e8`) after the v0.6.3/main CI flake, released `v0.7.0` at `6ac1dcb`. Main CI, all four release targets, publish, x86_64 checksum + 5/5 echo smoke, and the Homebrew tap update are green.

**Verification:** pre-push `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked` green (**405 lib + 8/9 ACP + 9 CLI**) plus all 12 web suites.

**Next step:** finish/integrate the already-implemented Stages 3–4; see [orchestration-feedback-loop](orchestration-feedback-loop.md).

**Next (Stages 3–4 from `plans.md`):**
1. Stage 3: `zori spawn` + explicit relationship metadata (`spawned_by`, `reviews`, `continues`) + orchestration limits (`manual`/`assisted`/`autonomous`, `max_nodes`, `max_depth`, `allowed_huskies`) + canvas auto-layout for dynamically added nodes.
2. Stage 4: Structured review verdict (`zori verdict approve|request-changes`) creating versioned follow-up iterations (`Executor v2 -> Reviewer v2`) atomically under `admission` lock before `Reviewer v1` settles `Done`.
