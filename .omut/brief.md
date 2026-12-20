---
status: active
updated: 2026-12-20
verified: 2026-12-20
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
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.7.6 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-19

## Now
**Latest release: v0.7.7** on `main` (`92aa720` + `7327894`, tag `v0.7.7`): P1 resource remediation + mobile input auto-zoom fix. Heavy node activity (turns, thoughts, tool calls, output, stderr) is offloaded to schema-2 append-only per-node `activity.jsonl` journals with sidecar byte indexes, incremental trust cursors, bounded `state.json`/compact SSE, fallible legacy mutations, and strict live/offline hydration (`GET /api/runs/:id`, `/events`, `zori runs show`/`output`). Harness executions use run-owned `zori-owned/tmp` + task-shared `zori-owned/build/cargo-target` with schema-1 inventory, Windows `TEMP`/`TMP`, and exact-component generated-directory capture exclusions audited in `diffstat.json`. New offline, dry-run-first `zori gc` safely reclaims old terminal run dirs, validated worktrees, exact `zori/<run-id>/<task>` branches, and inventoried caches under shared per-run kernel locks. Mobile console text inputs/textareas/selects compute at `16px` under `(pointer: coarse)` / `(max-width: 768px)` while keeping pinch zoom enabled. [Artifact thread](threads/artifact-offload.md) · [env/capture thread](threads/execution-env-capture.md) · [retention gc thread](threads/retention-gc.md) · [mobile thread](threads/mobile-console.md)

**Uncommitted candidate:** the compare-recommended hybrid mobile dialogue redesign is implemented and final-verified in an isolated worktree: shared rail-gutter node/planner turns (legacy planner bubbles retired), phone operator anchors and capsule composers, touch bottom sheets, explicit lazy-detail/proposal sync states, and viewport-aware keyboard behavior. Round-1 review fixes are applied; final gates, both Chromium dialogue regressions and focused desktop/390/320 rendered probes are green, with only a small e2e focus-wait race fixed during integration. It is not committed, merged, released or real-device verified. [Thread](threads/mobile-dialogue-redesign.md)

**Previous release: v0.7.6** on `main` (`c9e942a` + `86b20da`, bump/tag `38a3025`/`v0.7.6`): the v0.7.5 run-history ordering fix. No-op shutdowns, empty/error HTTP requests and recovery cancellation no longer rewrite untouched runs or mint false activity; additive trusted `activity_at` plus inferred legacy evidence drives `/api/runs`, the offline CLI and the Runs panel. Main CI (`50482071595`), Release (`50482073999`, 4 native targets + publish + `SHA256SUMS`) and tap update (`50483341724`, `Formula/zori.rb` URLs/digests) are green; linux x86_64 archive checksum verified, extracted binary reports `zori 0.7.6`, echo smoke passed 5/5. Accepted limits: exact pre-corruption activity is unrecoverable without internal legacy timestamps; live legacy runs use `updated_at` as fallback until their first trusted post-fix mutation. [Thread](threads/history-ordering-regression.md)

**Recent releases** (details in [log.md](log.md)):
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
- Review/integrate the hybrid mobile dialogue redesign candidate, then run the real-device phone pass over Tailscale. [Dialogue thread](threads/mobile-dialogue-redesign.md) · [mobile thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
