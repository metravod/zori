---
status: active
updated: 2026-12-16
verified: 2026-12-08
dreamed: 2026-12-08
by: agy/gemini-4-neon-medium
---
## Why
From running agents to engineering workflows: design, execute, observe and compare AI coding workflows across local CLI agents without juggling terminals. The design grows from real tasks.

## What it is
Zori is a local-first Rust CLI and embedded web console. A DAG connects tasks across local CLI agents (**Codex**, **Claude Code**, **OpenCode**, **Coddy**, **pi**, **Qwen Code**, **Antigravity (`agy`)**, plus custom CLIs in `~/.zori/harnesses.yml`). Tasks run in isolated Git worktrees by default, pass outputs and patches downstream, and can be compared or blind-judged. See [README](../README.md) and [usage guide](../docs/guide.md).

## Where it lives
- [Public repository](https://github.com/metravod/zori), default branch main · how: gh repo view metravod/zori · seen 2026-12-08
- [Release v0.7.1](https://github.com/metravod/zori/releases/tag/v0.7.1), four native archives and SHA256SUMS · how: gh release view v0.7.1 --repo metravod/zori · seen 2026-12-14
- [Release v0.7.0](https://github.com/metravod/zori/releases/tag/v0.7.0), four native archives and SHA256SUMS · how: gh release view v0.7.0 --repo metravod/zori · seen 2026-12-13
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.7.1 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-14

## Now
**Ready for merge on `feat/v0.7.3-canvas-orch-messages` (Task 1 of v0.8.0):** draft canvas orchestration controls (desktop + phone), canvas `continues` iteration folding (`v1 | v2` switcher + expand/fold), and lightweight inter-agent messaging (`zori message` / `zori messages`, scoped `/api/runs/:id/messages`, `# Zori team context` unread messages, `NodePanel` display). Independently reviewed (3 medium/low fixes applied); Rust gate green (450 lib + 8/9 ACP + 17 CLI); web suites run in CI. Next: merge/push and start Task 2 (headless dynamic `zori run` + Workflow Capture «Save as workflow» → `v0.8.0`). [Thread](threads/v0.8-autonomous-finish.md)

**Latest release: v0.7.2** on `main` (`4ee76e7`, tag `v0.7.2`, CI + 4 native targets + GitHub release green): runtime subgraph spawn and Planner Husky v1 — `zori spawn --file` batch subgraphs and single-node `--independent` spawns, atomic `POST /api/runs/:id/spawn` (per-task husky/permission/depth/cycle/reviewer admission, review-holds with downstream rewiring, on-disk `flow.yml` commit), `spawn-batch` Inbox cards on desktop/phone, and a built-in harness-less `planner` husky with the `zori-subplanner` skill. Independent `review` returned `request-changes`; all findings fixed before release (downstream-siblings-don't-wait documented in guide/skill/example, `wire_spawn_reviews` no longer rejects a valid `implement → test → review` batch, `self`-named node rejected, Fleet read hoisted out of the admission lock, indirect-rewiring documented). Gate in an isolated target: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test --locked` → **448 lib + 8/9 ACP + 16 CLI** green; no `web/` files touched (the 12 web suites run in CI). [Thread](threads/planner-subgraph-orchestration.md)

**Previous release: v0.7.1** on `main` (`f2c53cb`, tag `v0.7.1`, CI + 4 native targets + GitHub release + Homebrew tap green): Stages 3–4 dynamic orchestration — `orchestration` modes (manual/assisted/autonomous) with guardrails, agent `zori spawn`/`verdict`/`feedback`, versioned review-fix iterations with session continuation, operator approvals in the desktop/phone Inbox and via `zori runs actions|approve|reject`; independently reviewed (two review fix commits: test fixtures kept out of the host repo, typed orchestration refusals). [Thread](threads/orchestration-feedback-loop.md)

**Previous release: v0.7.0** on `main` (`6ac1dcb`, tag `v0.7.0`, CI + 4 native targets + GitHub release + Homebrew tap green). Recent shipped capabilities:
- **Runtime CLI, Team Context & diamond-DAG patch fix (v0.7.0):** control-plane discovery, scoped per-node agent tokens with post-revocation SSE close, operator/agent runtime commands, effective-input-aware `# Zori team context`, offline run inspection metadata, and incremental `delta.patch` transitive dependency chaining. [Thread](threads/runtime-cli-team-context.md)
- **Console re-render fix (v0.6.3):** live elapsed clocks tick locally instead of re-rendering the whole console every second, SSE frames coalesce, and the node model picker keeps what is typed while a run streams. See [log](log.md).
- **Console authentication & HTTPS exposure (v0.6.1):** password/session/Bearer auth, reverse-proxy `Host`/`Origin` guard, secure exposure defaults, logout revocation persistence, and secret scrubbing for spawned agents. [Thread](threads/ui-auth.md)
- **Per-node permission modes (v0.5.6, D15):** semantic `permission_mode` (`bypass`, `accept-edits`, `plan`, `default`) on flows and tasks, Brief-tab **Agent mode** selector, non-bypass card tag, and harness-specific CLI mapping. [Thread](threads/agent-mode-toggle.md)
- **Antigravity (`agy`) harness (v0.5.5):** stdin prompt delivery, `stream-json` parsing with per-turn usage and `ASK:` buffering, `--resume`, and `agy models` discovery. [Thread](threads/agy-harness.md)
- **Worktrees by default & Derby (v0.5.4, D16):** pinned-base Git worktrees with patch chaining, in-worktree `check:` runs, deterministic blind dossier with verbatim-quote anchors, bounded repair gate, and six-tab Derby dashboard on desktop and phone. [Thread](threads/derby.md)
- **Console redesign, Huskies & Compare (v0.5.0–v0.5.3):** phone layout, reusable Fleet **Huskies**, built-in **compare** husky with quote-anchored analysis, one-click console self-update, redesigned node transcript and planner chat. [Console redesign](threads/console-ui-redesign.md) · [Compare](threads/husky-compare.md)
- **Pre-launch README & repo metadata (2026-12-08):** updated [README](../README.md), [Cargo.toml](../Cargo.toml), and GitHub description/topics ahead of social launch (`docs/img/console.png` still awaits a fresh screenshot).
- **Devin over ACP (`devin-2dacp`, 2026-12-09):** built-in `devin` ACP connector (`devin acp [--model M] --process-model in-process`) wired on top of [src/runner/acp.rs](../src/runner/acp.rs) via [src/runner/acp_exec.rs](../src/runner/acp_exec.rs) with live streaming, thoughts/tool-calls, native permission ASK (`ask_timeout_secs`, dead-agent EOF detection), `session/set_mode` + unattended Bypass/reject handling, `SessionRef::Devin` (`session/load` resume with fallback), flushed `session/cancel` → SIGTERM, and `usage_source: "acp"`; removed legacy `src/watchdog/activity/devin.rs` / `CHISEL_PURE_ACP_STDERR` / `devin_access_question`. Review fixes applied (366 lib + 7 ACP + 5 CLI tests green).
- **OpenCode over ACP (v0.6.2, `opencode-2dacp`, 2026-12-12):** the Devin implementation arm was selected over the parallel Agy arm, rebased onto `v0.6.1` and released in `v0.6.2`; built-in `opencode` uses `opencode acp` with generalized `SessionRef::Acp`, config model/effort/mode selection, `session/load` resume, live streaming, client-side permission policy and cumulative-cost deltas. Full gate green (393 lib + 8/9 ACP + 7 CLI), direct OpenCode 1.19.6 wire probes passed, a real `zori run` returned `PONG` through the stock binary, and the release workflow published all four native archives. [Thread](threads/opencode-acp.md)

CI gates every push/PR (`cargo fmt --check`, `clippy -D warnings`, Rust + web suites). Full release history is in [log.md](log.md) and [log-archive/2026-11.md](log-archive/2026-11.md).

## Next
- Refresh `docs/img/console.png` (and add a Derby/Compare screenshot + GitHub social preview) before publishing social posts.
- Extend permission-mode switching (D15) to a personal/global default and flow-aware `/api/harnesses`. [Thread](threads/agent-mode-toggle.md)
- Smoke-test `pi` and `qwen` live with configured providers. [Thread](threads/harness-verification.md)
- Real-device phone pass over Tailscale. [Thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
