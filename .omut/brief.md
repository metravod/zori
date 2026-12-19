---
status: active
updated: 2026-12-18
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
- [Release v0.7.4](https://github.com/metravod/zori/releases/tag/v0.7.4), four native archives and SHA256SUMS · how: gh release view v0.7.4 --repo metravod/zori · seen 2026-12-18
- [Release v0.7.2](https://github.com/metravod/zori/releases/tag/v0.7.2), four native archives and SHA256SUMS · how: gh release view v0.7.2 --repo metravod/zori · seen 2026-12-16
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.7.3 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-17

## Now
**In progress on branch `feat/node-level-operations`:** runtime node control — pending-node live edits, cross-harness/model continuation with workspace/artifact handoff, stale/recovery repair fixes, admission/persistence hardening, and console controls — rebased onto v0.7.4; iteration v2 fixed all nine round-1 findings and iteration v3 all four round-2 findings and iteration v4 all three round-3 findings and iteration v5 the round-4 finding (write-ahead incomplete stamping plus post-deps corroboration) and iteration v6 the round-5 finding (latest-preparation outcome from the manifest) and iteration v7 the round-6 finding (unambiguous attempt ordering via per-task sequence numbers — no more destructive same-second misordering) iteration v8 the round-7 finding (legacy same-second ties resolve by artifact-directory evidence, genuinely unorderable journals are refused before the checkout is touched, and the refusal cannot poison the journal) and iteration v9 both round-8 findings (incomplete artifact evidence keeps the order ambiguous instead of trusting the surviving half, and attempt nonces are reserved against the journal so a refusal can never overwrite the original records); awaits the round-9 formal review. [Thread](threads/node-level-operations.md)

**Latest release: v0.7.4** on `main` (`94ddc55`, tag `v0.7.4`): the P0 remediation after the workhorse agent-zoo analysis — compact browser state synchronization (lightweight revision notices + shared/coalesced compact SSE + lazy per-node details instead of full-state clones every frame; measured 99.9985% byte savings per subscriber in the 26 MB synthetic benchmark) and the duplicate-`reason` serialization fix that made escalation runs unloadable after restart. All seven independent-review findings fixed before merge (monotonic lag recovery, stream-instance-scoped cursors, panic-free stale-cursor resets, `turn_lens` earlier-turn edit detection, serialized detail reads, Planner hash/spec consistency, benchmark correction); full Rust (462 lib + 8/9 ACP + 17 CLI) and 12 web suites green. Browser e2e still untested (no Chromium libs on the dev hosts). Next: Task 2 for **v0.8.0** — headless dynamic orchestration in `zori run` + Workflow Capture («Save as workflow»); then the P1 resource-management items from the workhorse analysis (tool_calls/stderr artifact offload, zori-owned scratch/build dirs, retention/gc). [Thread](threads/compact-ui-stream.md)

**Previous release: v0.7.3** on `main` (`67a4848`, tag `v0.7.3`): Task 1 of the v0.8.0 autonomous agents finish plan — draft canvas `orchestration` controls, canvas `continues` iteration folding, lightweight inter-agent messaging. [Thread](threads/v0.8-autonomous-finish.md)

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
