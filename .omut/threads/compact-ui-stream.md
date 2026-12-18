---
status: active
updated: 2026-12-18
by: devin/swe-2.1-high
---
# Compact active-run UI stream

**Goal:** stop sending every full `RunState` (including multi-megabyte transcript/tool output) to every browser tab on every progress mutation, without breaking the CLI's legacy full-state protocol, saved-run recovery, artifacts, Planner, graph, Compare/Derby or mobile panels.

**Where we got:** implemented in the `compact-ui-stream` isolated worktree and ready for independent review. `src/state.rs` now publishes lightweight revision notices; semantic transitions bypass a 250 ms browser coalescing window, compact frames are encoded once per published run revision and shared by subscribers, and slow compact clients resynchronise from one self-contained frame. Browser state moved to `/api/runs/:id/ui-events`; legacy `/events` and `GET /api/runs/:id` still expose full `RunState`. Transcript/output/stderr/messages/proposal detail for the selected node is lazy-loaded through `/api/runs/:id/nodes/:node/details` with epoch/append cursors. Planner detail is loaded only while visible, while its compact stream keeps status/proposal metadata alive hidden. In-flight detail responses are discarded when their run/chat owner is switched away before completion.

**Compatibility boundaries:** persisted `state.json` keeps the legacy shape (`rev`/`detail_epoch` are runtime-only and skipped); full turns, thoughts, tool calls, output and stderr remain in legacy state/artifacts. Raw tool-call payload content is deliberately not part of lazy detail because no browser panel renders it; counts stay in compact metadata. This change intentionally stops at delivery/display. Truncating stored tool output, restart/pending-node semantics and resource management belong to runtime-node-control.

**Verification:** `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (exit 0; pre-existing Cargo warning about unused `tower-http`); full `cargo test --locked` 457 lib + 8/9 ACP (live probe ignored) + 17 CLI green; final compact HTTP authorization/recovery test green; 12 web unit suites green (`store` 145 cases); `node --check web/*.js` and `git diff --check` green. Browser e2e files were attempted with the local Playwright install but Chromium cannot start on this host because system `libnspr4.so` is absent.

**Benchmark (synthetic ~26 MB history, 20 progress mutations/s for one minute):** one browser subscriber drops from a calculated 31,253,158,700 legacy bytes to a measured 461,071 compact bytes (99.9985% saving); five subscribers drop from a calculated 156,265,793,535 to a measured 2,305,355 bytes. Frames drop from a calculated 1,200 progress frames/subscriber to a measured 240 (3.87/s). Five tabs shared each frame: 241 compact encodings per run (initial + one per emitted revision), versus a calculated 6,010 full encodings under the old per-subscriber path.

**Open:** independent review by the downstream reviewer, then integration/merge with the sibling runtime-node-control patch. Browser e2e still needs a host with Chromium system libraries. The pre-created downstream `review-compact-ui-stream` is currently `stale` after a console restart; a fresh formal reviewer spawn was attempted with `codex/gpt-6.2-astra` and refused by the orchestration guardrail as `HTTP 409: orchestration timeout budget exhausted` (no pending action, no new reviewer node). The budget was not bypassed; rerunning/reviewing that stale node needs the operator/planner path outside this node's scope.
