---
status: active
updated: 2026-12-17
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
- [Release v0.7.3](https://github.com/metravod/zori/releases/tag/v0.7.3), four native archives and SHA256SUMS · how: gh release view v0.7.3 --repo metravod/zori · seen 2026-12-17
- [Release v0.7.2](https://github.com/metravod/zori/releases/tag/v0.7.2), four native archives and SHA256SUMS · how: gh release view v0.7.2 --repo metravod/zori · seen 2026-12-16
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.7.3 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-17

## Now
**Latest release: v0.7.3** on `main` (`67a4848`, tag `v0.7.3`, CI + 4 native targets + GitHub release + Homebrew tap green): Task 1 of the v0.8.0 autonomous agents finish plan — draft canvas `orchestration` controls on desktop & phone (mode pills, guardrails, planner hint), canvas `continues` iteration folding (`v1 | v2` switcher + expand/fold), and lightweight inter-agent messaging (`zori message` / `zori messages`, scoped `/api/runs/:id/messages`, `# Zori team context` unread messages, `NodePanel` display). Independently reviewed (3 medium/low fixes applied); full Rust (450 lib + 8/9 ACP + 17 CLI) and CI web suites green. Next: Task 2 for **v0.8.0** — headless dynamic orchestration in `zori run` + Workflow Capture («Save as workflow»). [Thread](threads/v0.8-autonomous-finish.md)

**In progress outside the release line:** the optimization run's isolated `compact-ui-stream` worktree implements compact browser state synchronization and lazy node details with legacy CLI/state compatibility; it is ready for independent review and integration rather than released. [Thread](threads/compact-ui-stream.md)

**Recent releases** (details in [log.md](log.md)):
- **v0.7.2** (`4ee76e7`): runtime subgraph spawn (`zori spawn --file`, `--independent`, atomic `spawn-batch` admission/review-holds/rewiring, Inbox cards) and built-in harness-less `planner` husky (`zori-subplanner`). [Thread](threads/planner-subgraph-orchestration.md)
- **v0.7.1** (`f2c53cb`): Stages 3–4 dynamic orchestration (`manual`/`assisted`/`autonomous` modes, guardrails, `zori spawn`/`verdict`/`feedback`, versioned review-fix iterations, Inbox approvals). [Thread](threads/orchestration-feedback-loop.md)
- **v0.7.0** (`6ac1dcb`): Runtime CLI, scoped per-node agent tokens, `# Zori team context`, offline run inspection, and diamond-DAG incremental `delta.patch` chaining. [Thread](threads/runtime-cli-team-context.md)
- **v0.6.1–v0.6.3**: OpenCode over ACP (`v0.6.2`), console auth & HTTPS exposure (`v0.6.1`), live clock/SSE re-render fix (`v0.6.3`). [OpenCode ACP](threads/opencode-acp.md) · [Auth](threads/ui-auth.md)
- **v0.5.0–v0.5.6**: per-node `permission_mode` (D15), Antigravity (`agy`) & Devin ACP harnesses, worktrees by default & Derby (D16), phone layout, Fleet Huskies & Compare. [Derby](threads/derby.md) · [Huskies](threads/console-ui-redesign.md)

CI gates every push/PR (`cargo fmt --check`, `clippy -D warnings`, Rust + web suites). Full release history is in [log.md](log.md) and [log-archive/2026-11.md](log-archive/2026-11.md).

## Next
- Refresh `docs/img/console.png` (and add a Derby/Compare screenshot + GitHub social preview) before publishing social posts.
- Extend permission-mode switching (D15) to a personal/global default and flow-aware `/api/harnesses`. [Thread](threads/agent-mode-toggle.md)
- Smoke-test `pi` and `qwen` live with configured providers. [Thread](threads/harness-verification.md)
- Real-device phone pass over Tailscale. [Thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
