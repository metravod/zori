---
status: active
updated: 2026-12-21
verified: 2026-12-21
dreamed: 2026-12-08
by: devin/swe-2-1-high
---
## Why
From running agents to engineering workflows: design, execute, observe and compare AI coding workflows across local CLI agents without juggling terminals. The design grows from real tasks.

## What it is
Zori is a local-first Rust CLI and embedded web console. A DAG connects tasks across local CLI agents (**Codex**, **Claude Code**, **OpenCode**, **Coddy**, **pi**, **Qwen Code**, **Antigravity (`agy`)**, plus custom CLIs in `~/.zori/harnesses.yml`). Tasks run in isolated Git worktrees by default, pass outputs and patches downstream, and can be compared or blind-judged. See [README](../README.md) and [usage guide](../docs/guide.md).

## Where it lives
- [Public repository](https://github.com/metravod/zori), default branch main · how: gh repo view metravod/zori · seen 2026-12-08
- [Release v0.7.6](https://github.com/metravod/zori/releases/tag/v0.7.6), four native archives and SHA256SUMS · how: gh release view v0.7.6 --repo metravod/zori · seen 2026-12-19
- [Release v0.7.5](https://github.com/metravod/zori/releases/tag/v0.7.5), four native archives and SHA256SUMS · how: gh release view v0.7.5 --repo metravod/zori · seen 2026-12-19
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.7.11 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-21

## Now
**Latest release: v0.7.11** on `main` (`7e07b31` + `04ad7d1`, tag `v0.7.11`): Polaris branding/PWA, zymi dialogs, unified dialogue/proposal editing and compact desktop UX hardening. CI (`50835874073`), Release (`50835873992`, four native targets + publish + `SHA256SUMS`) and tap update (`50839892695`, `e328d94`) are green; linux x86_64 checksum, extracted `zori 0.7.11` and echo smoke 5/5 verified. The operator waived the remaining physical iPhone/home-screen PWA check for this release; physical iOS/Android/PWA verification remains open. [Polaris thread](threads/polaris-desktop-review.md)

**Unreleased on `main`:** Polaris minor UI fixes — new PWA/home-screen icon, lowercase `zori` wordmark (bundled Unbounded subset), Logs/⌘K at the rail bottom, zymi dialog credits, `Edit fleet` sizing, clipped-select fix. See top of [log](log.md).

**Previous releases: v0.7.10** shipped the Zori Desktop workspace redesign; **v0.7.9** shipped the mobile console integration (measured per-edge phone graph, Chat/Settings/Artifacts drawers, per-chat Planner drafts); **v0.7.8** shipped shared node/Planner dialogue, phone composers and retryable lazy detail loading; **v0.7.7** shipped activity journals, run-owned execution dirs, retention GC and mobile focus-zoom fix. Details are in [log](log.md), [desktop](threads/desktop-redesign.md), [mobile](threads/mobile-console.md), [dialogue](threads/mobile-dialogue-redesign.md), [artifact](threads/artifact-offload.md), [execution](threads/execution-env-capture.md) and [retention](threads/retention-gc.md).

**Recent releases** (details in [log.md](log.md)):
- **v0.7.6** (`c9e942a` + `86b20da`/`38a3025`): v0.7.5 run-history ordering fix — no-op shutdowns and empty/error HTTP requests no longer mint false activity; trusted `activity_at` plus inferred legacy evidence drives run ordering. [Thread](threads/history-ordering-regression.md)
- **v0.7.5** (`4fa218e`): runtime node-level operations — atomic pending-node edits, cross-harness continue handoff, legacy workspace-trust hardening and console controls. [Thread](threads/node-level-operations.md)
- **v0.7.3** (`67a4848`): Task 1 of the v0.8.0 autonomous agents finish plan — draft canvas `orchestration` controls, canvas `continues` iteration folding, lightweight inter-agent messaging. [Thread](threads/v0.8-autonomous-finish.md)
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
- Run the mobile console on physical iOS and Android devices, including installed PWA mode and real keyboard/safe-area behavior. [Dialogue thread](threads/mobile-dialogue-redesign.md) · [mobile thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
