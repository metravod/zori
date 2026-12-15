---
status: done
updated: 2026-12-14
by: agy/gemini-4-neon-high
---
# Self-organizing agent teams — Stages 3–4 orchestration and feedback loop

**Goal:** finish and integrate Stages 3–4 from `/srv/dev/plans.md`: agent-spawned reviewers, structured verdicts, versioned continuation iterations, orchestration guardrails, assisted operator approvals, and canvas/phone provenance.

**Next step:** shipped in [v0.7.1](https://github.com/metravod/zori/releases/tag/v0.7.1) (2026-12-14). Review added `01c9adc` (HTTP fixtures use a throwaway non-git `cwd` instead of the ignored flow-level `workspace: flow`, so tests no longer register worktrees in the host repo) and `9be74b1` (typed `OrchestrationError` carries the 409/400 kind; restart-cancelled iterations clear the verdict's `pending_action_id`; guide notes restart-stale nodes are not held). Optional: a live smoke of an `assisted` flow with a real agent pair; Stages 5+ remain separate follow-ups.

## Branch & commits (base `266dcae` = `main`)

- Contract: `/srv/dev/zori-runs/prep-2dzori-2dmain-1797235185350/tasks/spec/r0/out.txt`
- Worktree / branch: `/srv/dev/zori-runs/prep-2dzori-2dmain-1797235185350/worktrees/impl` (`zori/prep-2dzori-2dmain-1797235185350/impl`)
- **`1463475`** — preserved the 37-file Stages 3–4 implementation (`+6642/-110`, including `src/runner/orchestration.rs`): `orchestration` config/validation, `Task::{spawned_by,reviews,continues}`, `ReviewVerdict`/`PendingAction`, scoped `/spawn` & `/verdict`, operator `/actions/{approve,reject}`, CLI `spawn`/`verdict`/`feedback`/`runs actions|approve|reject`, `ExecMode::Continue`, downstream holds, review gate, versioned iteration rewiring, raw `/patch` closed to agent tokens, team context/skill, canvas/phone/store UX, Rust/web tests.
- **`9b15fb5`** — stabilization, integration gaps, review hardening, and docs (`11 files, +466/-33`):
  - **Reload lock flake (`src/ui/runs.rs`):** explicit `ownership.unlock()` before fd drop in `spawn_persister`, closing the Linux `flock` + concurrent `fork`-before-`exec` race on `rerun_fix_persists_to_the_run_owned_flow_file_across_a_restart`.
  - **Cleanup flake (`src/ui/ui_tests.rs`):** deterministic `teardown_orchestration_fixture` (awaits `drivers.closed()`, removes run from `state.runs`, drops `RunHandle`, awaits `persister.finished()`) across orchestration HTTP tests and reload tests, eliminating `DirectoryNotEmpty` races.
  - **Headless capability & `review_gate` (`src/team.rs`, `src/runner/run.rs`, `src/runner/orchestration.rs`, `src/cli_runtime.rs`):** added `build_team_context_with_control(..., live_control)` and `OrchestrationSummary::live_control` (wired from `self.control.is_some()` and `false` on disk fallback); gated `review_gate` on `self.control.is_some()` so headless `zori run` neither advertises unreachable commands nor deadlocks static `reviews:` flows. Added `headless_run_hides_orchestration_actions_and_runs_static_reviewer_without_deadlock` and `omitted_and_manual_orchestration_preserve_v0_7_0_static_behavior`.
  - **Review hardening (`src/runner/orchestration.rs`, `web/store.js`, `web/store.test.mjs`):** guarded `Spawn` approval rewiring against non-Pending/non-restart-Stale downstream nodes; avoided redundant `/flow` refetch on initial SSE frame (`prev == null`).
  - **Docs (`docs/guide.md`, `skills/zori-config.md`):** added Stage 3–4 YAML reference, assisted/autonomous examples, CLI/operator reference, security/scoping rules, headless limitation, and v0.7.0 backward-compatibility note.

## Verification gate (2026-12-14)

**Verification trap:** machine-wide `/srv/dev/cargo-target` can serve stale test binaries across worktrees; always use an isolated `CARGO_TARGET_DIR` (e.g. `/tmp/zori-orch-target-agy`) and confirm orchestration tests appear in `-- --list`.

All gates green in `/srv/dev/zori-runs/prep-2dzori-2dmain-1797235185350/worktrees/impl` at `9b15fb5`:
- `cargo fmt --check` & `git diff --check` — pass;
- `cargo clippy --locked --all-targets -- -D warnings` — pass;
- `cargo test --locked` — **2 consecutive full runs green**: **434 lib + 8/9 ACP + 10 CLI**;
- `node --check web/*.js` and all 12 `web/*.test.mjs` (`store: 46`) — pass.

## Review (2026-12-14, opencode/glm-5.4)

No blocker/high findings; low/medium notes fixed in `9be74b1` or recorded in the log. Gate at `f2c53cb`: fmt, clippy, 435 lib + 8/9 ACP + 10 CLI, 12 web suites.

## Follow-ups (out of scope)

- Stale `zori/*orch*` branches and test worktrees were removed from `/srv/dev/zori` with operator approval on 2026-12-14.
- Offer `omut dream` consolidation after landing.
- Stages 5+ (`workflow_status`, dreams, self-improvement, workflow promotion) remain separate follow-ups.
