---
status: active
updated: 2026-12-28
verified: 2026-12-28
dreamed: 2026-12-08
by: devin/swe-2-1-high
---
## Why
From running agents to engineering workflows: design, execute, observe and compare AI coding workflows across local CLI agents without juggling terminals. The design grows from real tasks.

## What it is
Zori is a local-first Rust CLI and embedded web console. A DAG connects tasks across local CLI agents (**Codex**, **Claude Code**, **OpenCode**, **Coddy**, **pi**, **Qwen Code**, **Antigravity (`agy`)**, plus custom CLIs in `~/.zori/harnesses.yml`). Tasks run in isolated Git worktrees by default, pass outputs and patches downstream, and can be compared or blind-judged. See [README](../README.md) and the [docs index](../docs/README.md).

## Where it lives
- [Public repository](https://github.com/metravod/zori), default branch main · how: gh repo view metravod/zori · seen 2026-12-28
- [Release v0.8.7](https://github.com/metravod/zori/releases/tag/v0.8.7), four native archives and SHA256SUMS · how: gh release view v0.8.7 --repo metravod/zori · seen 2026-12-28
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.8.7 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-28

## Now
**In work: Teams / Pipelines / Research P0** (ADR `docs/design/teams-pipelines-research.md`, contract `docs/design/teams-pipelines-research-p0.md`): @backend (§B1–B4) and @frontend (§F1–F4) are implemented and gated in the uncommitted working tree; handed off to @qa for end-to-end verification before landing. [Thread](threads/teams-pipelines-research.md)

**Latest release: v0.8.7** on `main` (`ba2e589`, tag `v0.8.7`): worktree-mode Crew member cards now use a compact `.crew-ws` chip (`⎇ +A −B` diverged, `⎇` synced, `⎇ !` conflict; details in tooltip) instead of rendering the raw `zori/<run>/<member>` branch/path row that crowded the fixed 300×146px card. Feature `ad63586`; CI `52235972063`, Release `52235994897` (four native targets + publish on attempt 1) and tap update `52239006092` are green; the published body exactly matches the hand-written note, linux x86_64 checksum matches (`b34602b574e9db723ce2d7bf6769bda2e00d1fae263f7598e54080fe9d5be322`), extracted `zori 0.8.7` passed smoke echo 5/5, and formula commit `339ec23` matches all four digests. Host binary reports `zori 0.8.6`; `zori update --check` sees v0.8.7, but updating/restarting the console service remains external to the child session. [Worktrees thread](threads/crew-worktrees.md)

**Previous hotfix: v0.8.6** on `main` (`c0b617c`, tag `v0.8.6`): Crew worktree creation with a relative `zori-runs` root now absolutizes trunk/member worktree paths, fixing first-use bootstrap failure. Release `51782396901` and CI are green; during v0.8.7 preparation the evidence gap was closed — published body exactly matches the hand-written note, linux x86_64 checksum `2f01066e2259e3158db5718ad38f9ef43a97a66c4f0caf3e683711cd9f6db756` matched, extracted `zori 0.8.6` passed smoke echo 5/5, and scheduled tap update `51797100143` wrote formula commit `fd42fac` with all four digests matching. [Worktrees thread](threads/crew-worktrees.md)

**Earlier release: v0.8.5** on `main` (`5c4a320`, tag `v0.8.5`): scientific Derby, pipeline arms and whole-run `zori derby --runs`. Release and tap verification are green; full evidence is in [log](log.md). [Thread](threads/derby-experiments.md)

**Earlier release: v0.8.4** on `main` (`4a702f3`, tag `v0.8.4`): ADR D20 fault tolerance — failure classification/retry policy, workspace-preserving `off|ask|auto` failover with handoff brief v2, in-place Skipped repair/`unblock`, desktop+phone failover UI, docs and regression coverage. Release evidence and the runner-acquisition retry are recorded in [log](log.md). [Thread](threads/fault-tolerance.md)

**Earlier release: v0.8.3** on `main` (`41e0c05`, tag `v0.8.3`): Codex headless approval repair (`f49ae74`) and Crew canvas message links (`557e1c4`), with the docs restructure first packaged. CI `51281706445`, Release `51281710491` (four native targets + publish) and tap update `51284831627` are green; the published body is the hand-written note, linux x86_64 checksum matches, extracted `zori 0.8.3` passed smoke echo 5/5, and formula commit `95c849c` matches all four digests. Host binary reports `zori 0.8.2`; `zori update --check` sees v0.8.3, but updating/restarting the console service remains external to the child session. [Codex thread](threads/codex-harness.md) · [links thread](threads/crew-message-links.md) · [docs thread](threads/docs-restructure.md)

**Earlier release: v0.8.2** on `main` (`987d101`, tag `v0.8.2`): Crew per-member worktrees (ADR D19 P0–P3 — attribution, isolation/trunk, automatic `integration-fix`, participant/operator land, upstream sync, Workspace/Trunk UI and migration) plus the Polaris ASK dialogue. CI `51071250679`, Release `51071254396` (four native targets + publish) and tap update `51075154517` are green; the published body is the hand-written note, linux x86_64 checksum matches, extracted `zori 0.8.2` passed smoke echo 5/5, and formula commit `80e0586` matches all four digests. [Worktrees thread](threads/crew-worktrees.md) · [ASK thread](threads/ask-dialogue.md)

**Earlier release: v0.8.1** on `main` (`d7fa7f5`, tag `v0.8.1`): equal `New Pipeline` / `New Crew` Polaris primary buttons in the desktop rail across expanded and 68px folded states, plus the first working hand-written-release-notes publish path. CI `50979298167`, Release `50979301497` (four native targets + publish) and tap update `50981907826` are green; the published body is the hand-written note, linux x86_64 checksum matches, extracted `zori 0.8.1` passed smoke echo 5/5, and formula commit `5d079d5` matches all four digests. [Rail buttons thread](threads/rail-create.md).

**Earlier release: v0.8.0** on `main` (`1ffc2bc`, tag `v0.8.0`): Zori Crew MVP — a standing-team mode next to Pipeline: named members sharing one cwd and one Team Chat, structured agent routing (`zori crew`), hops/depth/queue budgets with cycle detection, pause/stop, restart auto-pause, `output.md`/`changes.diff`/published artifacts, desktop + phone UI. All 7 operator decisions (ADR §11.2) implemented; independent review closed at the polish stage. Release run `50963823525`, CI `50963819881`, tap update `50967378685` green; linux x86_64 checksum and `zori 0.8.0` verified. Release body now comes from `docs/release-notes/<tag>.md`. Not done: physical-device check of the Crew phone layout. [Crew thread](threads/crew.md)

**What it is: Zori Crew MVP** — shipped in v0.8.0: a standing team mode next to Pipeline, with named members sharing one cwd and one Team Chat, structured agent routing (`zori crew say --ask|--handoff|--reply`, `zori crew publish`), hops/depth/queue budgets with cycle detection, pause/stop, restart auto-pause, `output.md`/`changes.diff`/published artifacts, desktop + phone UI. Design source: `docs/design/crew.md`. Physical-device check of the Crew phone layout and a docs-only pilot are still open. [Crew thread](threads/crew.md)

**Previous release: v0.7.12** on `main` (`3b71a71` + `e5f07b7`, tag `v0.7.12`): Polaris minor UI fixes — new PWA/home-screen icons, lowercase `zori` wordmark (bundled Unbounded subset, OFL), Logs/⌘K at the rail bottom, zymi dialog credits, `Edit fleet` sizing, auto-height `select.inp`; `settings.e2e.mjs` now launches the Playwright-managed Chromium so the whole browser suite runs on Linux. CI (`50890079053`), Release (`50890079010`, four native targets + publish + `SHA256SUMS`) and tap update (`50892721607`, `f3eb099`) are green; linux x86_64 checksum, extracted `zori 0.7.12` and echo smoke 5/5 verified. Physical iPhone/home-screen install of the new icon remains unverified (operator waived for this release); physical iOS/Android/PWA verification remains open. [Polaris thread](threads/polaris-desktop-review.md)

**Previous releases: v0.7.11** shipped the Polaris branding/PWA redesign, zymi dialogs, unified dialogue/proposal editing and compact desktop UX hardening; **v0.7.10** shipped the Zori Desktop workspace redesign; **v0.7.9** shipped the mobile console integration (measured per-edge phone graph, Chat/Settings/Artifacts drawers, per-chat Planner drafts); **v0.7.8** shipped shared node/Planner dialogue, phone composers and retryable lazy detail loading; **v0.7.7** shipped activity journals, run-owned execution dirs, retention GC and mobile focus-zoom fix. Details are in [log](log.md), [desktop](threads/desktop-redesign.md), [mobile](threads/mobile-console.md), [dialogue](threads/mobile-dialogue-redesign.md), [artifact](threads/artifact-offload.md), [execution](threads/execution-env-capture.md) and [retention](threads/retention-gc.md).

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
- Teams / Pipelines / Research split of Runs (draft ADR, P0 independent of experiment details; P1/P2 wait for the operator's experiments). [Thread](threads/teams-pipelines-research.md)
- Update/restart the console host onto v0.8.7 outside the child session, check the Crew phone layout on a physical device, observe the first real default-worktree Crew, and run the docs-only pilot with a real team. [Crew thread](threads/crew.md)
- Refresh `docs/img/console.png` (and add a Derby/Compare screenshot + GitHub social preview) before publishing social posts.
- Extend permission-mode switching (D15) to a personal/global default and flow-aware `/api/harnesses`. [Thread](threads/agent-mode-toggle.md)
- Smoke-test `pi` and `qwen` live with configured providers. [Thread](threads/harness-verification.md)
- Run the mobile console on physical iOS and Android devices, including installed PWA mode and real keyboard/safe-area behavior. [Dialogue thread](threads/mobile-dialogue-redesign.md) · [mobile thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
