---
status: active
updated: 2026-12-19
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
- [Release v0.7.5](https://github.com/metravod/zori/releases/tag/v0.7.5), four native archives and SHA256SUMS · how: gh release view v0.7.5 --repo metravod/zori · seen 2026-12-19
- [Release v0.7.4](https://github.com/metravod/zori/releases/tag/v0.7.4), four native archives and SHA256SUMS · how: gh release view v0.7.4 --repo metravod/zori · seen 2026-12-18
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.7.5 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-19

## Now
**In flight:** v0.7.5 run-history ordering regression fix on `zori/fix-2dzori-2dhistory-2dorder-1797671577569/implement-2dordering-2dfix`: no-op shutdown/stop cancellation no longer rewrites or republishes untouched runs, and legacy corrupted history is ordered by persisted-or-inferred activity evidence without modifying live user data. Local Rust/web gates are green; downstream review/merge is pending. [Thread](threads/history-ordering-regression.md)

**Latest release: v0.7.5** on `main` (bump `74dd27a`, macOS release-CI test fixes `eb4bf19` and `4fa218e`, tag `v0.7.5` → `4fa218e`): runtime node-level operations — atomic pending-node live edits (`POST /api/runs/:id/update-node` + per-run `<run>/flow.yml` persistence), cross-harness/model `rerun` `mode: "continue"` with workspace/artifact handoff, Derby blind-dossier freshness & watchdog ASK chronology across transcript resets, legacy v0.7.4 workspace-trust hardening (write-ahead incomplete stamping, per-task attempt sequence numbers, refusal on unorderable journals), and console Brief/RerunMenu controls. Main CI (`50459756051`), Release (`50459948313`, all 4 native targets + publish + `SHA256SUMS`), and Homebrew tap (`50461107925`, `Formula/zori.rb` on `v0.7.5`) all green; linux x86_64 archive checksum + `zori 0.7.5` + `smoke-echo.yml` (5/5) verified. Accepted edge case from `review-v9`: restoring both legacy v0.7.4 attempt directories via non-preserving `cp -R` can invert mtime tie-breaking on a same-second journal. [Thread](threads/node-level-operations.md)

**Previous release: v0.7.4** on `main` (`94ddc55`, tag `v0.7.4`): compact browser state synchronization (lightweight revision notices + shared/coalesced compact SSE + lazy per-node details) and the duplicate-`reason` escalation-serialization fix. Next: Task 2 for **v0.8.0** — headless dynamic orchestration in `zori run` + Workflow Capture («Save as workflow»); then the P1 resource-management items from the workhorse analysis (tool_calls/stderr artifact offload, zori-owned scratch/build dirs, retention/gc). [Thread](threads/compact-ui-stream.md)

**Recent releases** (details in [log.md](log.md)):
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
- Real-device phone pass over Tailscale. [Thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
