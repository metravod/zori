---
status: done
updated: 2026-11-28
by: codex/GPT-6, coddy/qwen3.8-flash-next-ru
---
# Console project folder setting

**Goal:** Remember the console project folder across restarts and fix the working directory of each node and planner chat at creation.

**Where we got:** The Rust API at `/api/settings` reads and writes `default_cwd` in `~/.zori/settings.json`. New chats copy the selected directory into their flow and planner prompt. The existing task schema carries the console's per-node choice in `task.cwd`.

**Verified (server):** `cargo test` passed 220 tests. A real `zori ui` server with a temporary home and a shell harness returned null on a clean config and returned A after saving and restarting. Invalid paths returned 400. A read-only settings directory returned 500 and preserved the prior file. The shell's `pwd -P` and attempt metadata agreed for the first node (A), second node (B), new planner (B), continued and explicitly targeted chats (A), and both legacy workspace modes. The planner prompt named the same directory as the process. Proposal launch preserved explicit `task.cwd` with and without a canvas payload.

**Independent server review (2026-11-28, opencode/GLM-5.3):** Two defects fixed. (1) A corrupt `~/.zori/settings.json` used to 500 GET, PATCH and every default chat with no API path to recovery; GET now degrades to `{"default_cwd":null}` with a server-side warning (the picker re-asks) and PATCH rebuilds the file — the same discipline as corrupt manifests and malformed `harnesses.yml`. (2) `rerun`'s persistence gate skipped the run-owned `<run>/flow.yml`, so a Brief cwd edit reached the process but evaporated on restart (handoff from the client review); the gate now covers the run's own tree and a Rust regression pins patch → edit → real process cwd → reloaded flow. Added HTTP-status-level tests for the whole GET/PATCH contract (400 reasons with the setting preserved, 500 on save failure with no temp files, restart round-trip) and the chat cwd priority ladder. 227 Rust tests and 32 live server checks (temp HOME + shell probe harness) green.

**Verified (frontend):** The client fetches `/api/settings` on boot and shows a `FolderPicker` modal when `default_cwd` is null. On save the top bar displays the returned path; clicking it re-opens the picker. New nodes created manually inherit `default_cwd` into their `task.cwd`. Existing nodes keep their own `cwd` when the default changes. The Planner panel no longer has a separate folder input. The **Brief** tab shows an editable "Working directory" field. Proposal merges preserve existing-node `cwd` and only apply `default_cwd` to new nodes that lack their own. All tests pass: 220 Rust, 11 settings client, 16 graph, 48 md.

**Known limits (open, recorded 2026-11-28 final report):** the client `api()` renders an error body as raw JSON text (`{"error":…}`) — the reason reaches the picker but is not formatted; a `web/` side polish, no Rust involvement. A run booted from an arbitrary file outside `flows_root` and never graph-patched still keeps a rerun cwd edit in memory only: the persistence gate deliberately covers just `flows_root` and `<run>/flow.yml`, so that edit evaporates on restart (surprise-write protection, same discipline as `spec_to_yaml` never rewriting saved pipelines). The non-unix fallback of `check_directory_access` is covered by compilation only — all live checks ran on the macOS unix branch (`faccessat`).

**Files changed:** `web/app.js`, `web/graph.js`, `web/store.js`, `web/panels.js`, `web/icons.js`, `web/settings.test.mjs` (new), `web/settings.e2e.mjs` (new), `src/ui/settings.rs` (new), `src/ui/chat.rs`, `src/ui/control.rs`, `src/ui/guard.rs`, `src/ui/router.rs`, `src/ui/ui_tests.rs`.

**Next step:** Independent browser/server/harness review completed; see [client fixes, evidence and server persistence follow-up](console-cwd-client-review.md).
