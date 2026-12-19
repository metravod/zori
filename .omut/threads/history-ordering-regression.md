---
status: active
updated: 2026-12-19
by: devin/swe-2-1-high
---
# Run history ordering regression

**Goal:** fix the v0.7.5 regression where a mass restart/shutdown rewrote `updated_at` across historical runs, making planner chats and pipeline runs appear lost in `/api/runs`.

**Where we got:** merged to local `main` through `86b20da`; the v0.7.6 release bump is being prepared on top. No-op pending-action cancellation, terminal shutdown settling and the reviewed empty/error HTTP requests no longer stamp `updated_at`, increment `rev`, publish a revision or dirty the persister. `RunState` has additive optional `activity_at` for post-fix trusted mutation activity; legacy states without it are ordered by inferred internal evidence (creation, turns/thoughts/tool calls, attempts, node lifecycle timestamps, messages, actions, proposals, verdicts, watchdog nudges), with corrupted terminal `updated_at` ignored and live legacy `updated_at` retained only as a fallback for untimestamped progress. `/api/runs` and the offline CLI disk fallback use the same effective activity ordering; the Runs panel displays that activity. Summary fields are additive.

**Review findings closed:**
1. *high — recovery cancellation stayed memory-only:* `load_run` now persists the snapshot whenever it cancels a pending action, even if every node was already terminal; the cancellation stamps trusted `updated_at`/`activity_at` once, so a second reload reuses the persisted `resolved_at` instead of moving the run again. Regression: `recovery_cancellation_is_persisted_and_not_repeated_on_reload` checks memory, bytes on disk, a second load and `/api/runs`.
2. *medium — no-op HTTP requests created trusted activity:* proposal placement uses a conditional mutation that can return its outcome, so missing/hash-mismatched/already-placed cards publish nothing; graph patches whose final effective graph is unchanged return before topology/state commit, covering `{}` and other exact no-op edits without changing real add/remove semantics. Regression: `no_op_http_requests_preserve_revision_ordering_and_state_file` exercises the reviewed HTTP entries and asserts `rev`, ordering and byte-identical `state.json`; proposal unit coverage pins the no-revision outcomes.
3. *low — chat-turn ordering was not proven:* the state evidence test now makes the chat turn the maximum timestamp, and `runs_list_orders_legacy_chat_by_last_turn_evidence` places a legacy chat relative to a pipeline through `/api/runs` in a way that fails if `turn.ts` is ignored.

**Verification:** `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (only the pre-existing `tower-http` manifest warning); `cargo test --locked` (509 lib passed + 1 ignored, 8/9 ACP with the live probe ignored, 17/17 CLI); all 12 `web/*.test.mjs` suites green under the available bundled Node v22.23.5; `node --check web/panels.js`; `git diff --check`. Live `/srv/dev/zori-runs`, `/srv/dev/zori-flows` and the running server were not modified.

**Next step:** push the v0.7.6 release commit/tag, verify Release CI, Homebrew tap and a fresh install, then record the release meta. Remaining accepted risks: exact pre-corruption activity cannot be reconstructed when a legacy run has only the mass-written `updated_at` and no internal timestamped evidence; live legacy runs still use `updated_at` as a conservative fallback until their first trusted post-fix mutation; independent post-merge review/browser verification remains useful but is not a known blocker.
