---
status: active
updated: 2026-12-09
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
- [Release v0.5.6](https://github.com/metravod/zori/releases/tag/v0.5.6), four native archives and SHA256SUMS · how: gh release view v0.5.6 --repo metravod/zori · seen 2026-12-08
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.5.6 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-08

## Now
**Latest release: v0.5.6** on `main` (`feecdb5`, tag `v0.5.6`, CI + 4 native targets + Homebrew tap green). Recent shipped capabilities:
- **Per-node permission modes (v0.5.6, D15):** semantic `permission_mode` (`bypass`, `accept-edits`, `plan`, `default`) on flows and tasks, Brief-tab **Agent mode** selector, non-bypass card tag, and harness-specific CLI mapping. [Thread](threads/agent-mode-toggle.md)
- **Antigravity (`agy`) harness (v0.5.5):** stdin prompt delivery, `stream-json` parsing with per-turn usage and `ASK:` buffering, `--resume`, and `agy models` discovery. [Thread](threads/agy-harness.md)
- **Worktrees by default & Derby (v0.5.4, D16):** pinned-base Git worktrees with patch chaining, in-worktree `check:` runs, deterministic blind dossier with verbatim-quote anchors, bounded repair gate, and six-tab Derby dashboard on desktop and phone. [Thread](threads/derby.md)
- **Console redesign, Huskies & Compare (v0.5.0–v0.5.3):** phone layout, reusable Fleet **Huskies**, built-in **compare** husky with quote-anchored analysis, one-click console self-update, redesigned node transcript and planner chat. [Console redesign](threads/console-ui-redesign.md) · [Compare](threads/husky-compare.md)
- **Pre-launch README & repo metadata (2026-12-08):** updated [README](../README.md), [Cargo.toml](../Cargo.toml), and GitHub description/topics ahead of social launch (`docs/img/console.png` still awaits a fresh screenshot).
- **Devin over ACP (`devin-2dacp`, 2026-12-09):** built-in `devin` ACP connector (`devin acp [--model M] --process-model in-process`) wired on top of [src/runner/acp.rs](../src/runner/acp.rs) via [src/runner/acp_exec.rs](../src/runner/acp_exec.rs) with live streaming, thoughts/tool-calls, native permission ASK (`ask_timeout_secs`, dead-agent EOF detection), `session/set_mode` + unattended Bypass/reject handling, `SessionRef::Devin` (`session/load` resume with fallback), flushed `session/cancel` → SIGTERM, and `usage_source: "acp"`; removed legacy `src/watchdog/activity/devin.rs` / `CHISEL_PURE_ACP_STDERR` / `devin_access_question`. Review fixes applied (366 lib + 7 ACP + 5 CLI tests green).

CI gates every push/PR (`cargo fmt --check`, `clippy -D warnings`, Rust + web suites). Full release history is in [log.md](log.md) and [log-archive/2026-11.md](log-archive/2026-11.md).

## Next
- Refresh `docs/img/console.png` (and add a Derby/Compare screenshot + GitHub social preview) before publishing social posts.
- Extend permission-mode switching (D15) to a personal/global default and flow-aware `/api/harnesses`. [Thread](threads/agent-mode-toggle.md)
- Smoke-test `pi` and `qwen` live with configured providers. [Thread](threads/harness-verification.md)
- Real-device phone pass over Tailscale. [Thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
