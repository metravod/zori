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
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.7.8 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-20

## Now
**Latest release: v0.7.8** on `main` (`d9702b7`, bump/tag `v0.7.8`): the compare-recommended hybrid mobile dialogue redesign. Node transcripts and planner chat now share one rail-gutter turn primitive — role glyph/name, turn number, timestamp, planner model tag, markdown agent/planner bodies, plaintext operator prompts, long-turn folding, copy-as-shown/copy-markdown/copy-reference actions, follow-tail new-output pill — and the legacy planner bubble presentation is retired entirely. Phone adds right-aligned width-limited operator anchors, capsule composers with 16px inputs, pinned wrapping ASK options with centered 44px chips, keyboard-trapped bottom sheets with explicit focus restoration, coarse-pointer true-44px targets, wide-table scroll containment, safe-area padding, and pinch-scale-aware `visualViewport` keyboard compression that hides bottom navigation and leaves no empty metrics strip. Lazy detail failures became retryable inline errors with owner-generation guards on both completion paths; proposal-only planner turns omit the misleading `no reply` body. Gates green pre-release: fmt, clippy, `cargo test --locked` (584 lib + 1 ignored, 8/9 ACP, 22/22 CLI), 14/14 web suites, both Chromium dialogue e2e suites, rendered probes at desktop/390/320. Main CI (`50654524000`), Release (`50654526980`, 4 native targets + publish + `SHA256SUMS`) and tap update (`50655739787`, `Formula/zori.rb` URLs/digests match `SHA256SUMS`) are green; linux x86_64 archive checksum verified, extracted binary reports `zori 0.7.8`, echo smoke passed 5/5. Accepted gap: no physical iOS Safari/Android Chrome pass — real safe-area, IME/keyboard, text-selection and tap-highlight verification stay open. [Dialogue thread](threads/mobile-dialogue-redesign.md) · [mobile thread](threads/mobile-console.md)

**Previous release: v0.7.7** on `main` (`92aa720` + `7327894`, tag `v0.7.7`): P1 resource remediation + mobile input auto-zoom fix. Heavy node activity (turns, thoughts, tool calls, output, stderr) is offloaded to schema-2 append-only per-node `activity.jsonl` journals with sidecar byte indexes, incremental trust cursors, bounded `state.json`/compact SSE, fallible legacy mutations, and strict live/offline hydration (`GET /api/runs/:id`, `/events`, `zori runs show`/`output`). Harness executions use run-owned `zori-owned/tmp` + task-shared `zori-owned/build/cargo-target` with schema-1 inventory, Windows `TEMP`/`TMP`, and exact-component generated-directory capture exclusions audited in `diffstat.json`. New offline, dry-run-first `zori gc` safely reclaims old terminal run dirs, validated worktrees, exact `zori/<run-id>/<task>` branches, and inventoried caches under shared per-run kernel locks. Mobile console text inputs/textareas/selects compute at `16px` under `(pointer: coarse)` / `(max-width: 768px)` while keeping pinch zoom enabled. [Artifact thread](threads/artifact-offload.md) · [env/capture thread](threads/execution-env-capture.md) · [retention gc thread](threads/retention-gc.md) · [mobile thread](threads/mobile-console.md)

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
- Review/integrate the hybrid mobile dialogue redesign candidate, then run the real-device phone pass over Tailscale. [Dialogue thread](threads/mobile-dialogue-redesign.md) · [mobile thread](threads/mobile-console.md)
- Canvas composition (nodes from runner/dir/skills → huskies) and remaining engine follow-ups (F4 history comments, `approve: true`, Coddy stage-2 turn streaming). [Canvas](threads/canvas-composition.md) · [Follow-ups](threads/one-engine-followups.md) · [Coddy stage 2](threads/coddy-live-activity.md)
- Repeat the exact Devin/Codex Derby comparison once provider quota resets, and confirm D3/D6 amendments with the operator. [Derby](threads/derby.md) · [Decisions](decisions.md)
