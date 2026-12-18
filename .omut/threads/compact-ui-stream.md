---
status: done
updated: 2026-12-18
by: devin/swe-2.1-medium
---
# Compact active-run UI stream

**Goal:** stop sending every full `RunState` (including multi-megabyte transcript/tool output) to every browser tab on every progress mutation, without breaking the CLI's legacy full-state protocol, saved-run recovery, artifacts, Planner, graph, Compare/Derby or mobile panels.

**Where we got:** implemented in the `compact-ui-stream` isolated worktree, reviewed at `3244b37` (`changes_requested`, seven findings), round-1 fixes implemented on `fix/compact-stream-findings`. `src/state.rs` publishes lightweight revision notices; compact frames are encoded once per published run revision and shared by subscribers; browser state moved to `/api/runs/:id/ui-events`; legacy `/events` and `GET /api/runs/:id` still expose full `RunState`. Detail for the selected node is lazy-loaded through `/api/runs/:id/nodes/:node/details` with epoch/append cursors.

**Round-1 review findings → fixes:**
1. *high — rev 34→19 after lag resync (runs.rs:226):* the handler re-subscribes before reading the authoritative frame, so the stale queue is dropped entirely and delivery is monotonic within one stream instance. Regression: `compact_sse_stream_recovers_monotonically_after_lag` starves a real receiver past the capacity-16 channel with urgent revisions and asserts monotonic recovery on the extracted stream loop.
2. *high — revision restart after server restart (store.js:243):* every emitter now stamps compact frames and detail responses with a boot+serial `stream_instance`; browsers scope detail cursors and the revision-regression guard to one instance and refetch cursorless when it changes. Regression: instance assertions in `compact_ui_state_and_lazy_node_details_keep_heavy_payloads_scoped` + store suite instance case.
3. *high — panic on stale turn cursor under the state mutex (runs.rs:309):* boundary-safe indexing; impossible cursors degrade to `reset` (a panic would have poisoned the run mutex). Regression: impossible-cursor cases in the same HTTP test assert reset payloads and a still-consistent run afterwards.
4. *high — ACP append to an earlier turn invisible to the suffix protocol (runs.rs:326):* detail responses carry per-turn `turn_lens`; the client compares its frozen prefix lengths and restarts cursorless on mismatch. Regression: store suite `turn_lens` case.
5. *high — A→B→A stranded Loading + parallel full reads (store.js:242):* one in-flight read per detail key (continuations catch up incrementally), and a response dropped because its owner was switched away re-triggers the load. Regressions: store suite serialization and A→B→A cases.
6. *high — Planner merged hash of proposal B with spec of proposal A (store.js:310):* `plannerNode` strips `spec`/`preview` unless the lazy detail hash matches the compact `proposal_meta` hash; Place/Run stay disabled until the matching detail lands (the server hash guard cannot catch this because the hash itself matches). Regression: store suite hash-consistency case.
7. *low — benchmark legacy bytes underestimated:* the legacy baseline now accounts for the growing `progress.bytes` counter digits (2,493 B/subscriber at 1,200 changes); the savings conclusion is unchanged.

**Out of scope / pre-existing:** the stock `settings.e2e` selector failure predates this change in the base (reviewer verified); browser e2e still needs a host with Chromium system libraries. Truncating stored tool output, restart/pending-node semantics and resource management belong to runtime-node-control.

**Verification:** `cargo fmt --check` clean; `cargo clippy --locked --all-targets -- -D warnings` clean; full `cargo test --locked` green (incl. the monotonic-lag regression and impossible-cursor HTTP cases); 12 web suites green (`store` 161 cases incl. five new regression blocks); `node --check web/*.js` clean.

**Done:** merged into `main` and released as **v0.7.4** (`94ddc55`, tag `v0.7.4`) together with `fix/pending-action-reason` (5e3421b) — the escalation `reason`/`escalation_reason` duplicate-key fix with backward-compatible legacy decoding. The merge conflict was confined to the `src/state.rs` test module; both test suites kept, full gates green on the integration tree (462 lib + 8/9 ACP + 17 CLI + 12 web suites). Independent re-review not yet done; browser e2e still untested. Remaining P1 items from the workhorse analysis (tool_calls/stderr artifact offload, zori-owned scratch/build dirs, run retention/gc, container-per-task isolation) are not part of this thread.
