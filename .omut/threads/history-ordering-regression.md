---
status: active
updated: 2026-12-19
by: devin/swe-2-1-high
---
# Run history ordering regression

**Goal:** fix the v0.7.5 regression where a mass restart/shutdown rewrote `updated_at` across historical runs, making planner chats and pipeline runs appear lost in `/api/runs`.

**Where we got:** implemented on `zori/fix-2dzori-2dhistory-2dorder-1797671577569/implement-2dordering-2dfix` in the isolated ordering-fix worktree. No-op pending-action cancellation and no-op terminal shutdown settling no longer stamp `updated_at`, increment `rev`, publish a revision or dirty the persister. `RunState` has additive optional `activity_at` for post-fix trusted mutation activity; legacy states without it are ordered by inferred internal evidence (creation, turns/thoughts/tool calls, attempts, node lifecycle timestamps, messages, actions, proposals, verdicts, watchdog nudges), with corrupted terminal `updated_at` ignored and live legacy `updated_at` retained only as a fallback for untimestamped progress. `/api/runs` and the offline CLI disk fallback use the same effective activity ordering; the Runs panel displays that activity. Summary fields are additive.

**Verification:** final local gates green before commit — `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (the pre-existing `tower-http` manifest warning still prints but the gate exits zero); `cargo test --locked` (506 lib passed + 1 ignored, 8/9 ACP with the live probe ignored, 17/17 CLI); all 12 `web/*.test.mjs` suites green under Node v22.24.0; `node --check web/panels.js`; `git diff --check`.

**Next step:** `review-ordering-fix` should review the branch without editing code, especially the trusted-legacy boundary (`activity_at` absent vs present), the crate-internal `mutate_if_changed` closure contract, and the cached per-emitter legacy evidence used to avoid rescanning large transcripts on every `/api/runs` poll. After findings are closed, `apply-review-fixes` owns the merge-ready patch. Live `/srv/dev/zori-runs`, `/srv/dev/zori-flows` and the running server were not modified.
