---
status: active
updated: 2026-12-03
by: devin/swe-2.1-high
---
# Console UI polish

**Goal:** four focused console fixes on `redesign/ui-polish`: vertically scrollable timeline lanes with synchronized node names, Fleet's visible Models copy renamed to Harness, a question-only amber Need-you state, and planner proposals separated from generic attention.

**Where we got:** implemented in the linked worktree. The timeline lanes scroller owns both axes and the names column follows by inverse transform; the Fleet tab and empty-fleet dialog copy say Harness; the Need-you button is neutral until an open ASK question makes it amber, while failures remain ordinary inbox items; proposals no longer enter `attention()`, desktop and phone show cyan planner-specific indicators, and `POST /api/runs/:id/place-proposal` records a hash-guarded `placed_at` marker so the active indicator survives reloads and clears after placement. Placement does not consume the proposal: Run and Reject remain available, preserving the existing direct-launch flow.

**Verified:** `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings`; 305/305 library tests with the pre-existing `devin_activity_reaches_running_node_without_polluting_its_reply` timeout skipped (the same test fails on unmodified main in this environment); 5/5 CLI integration tests; all web suites (`phone` 53, `settings` 34, `store` 21, `graph` 16, `md` 48, `version` 35, compare TAP 6, husky suite); syntax checks for every `web/*.js`; `git diff --check`.

**Not verified:** no browser-level pass — Chromium/Playwright are unavailable here. In particular, timeline wheel/scroll synchronization with 20–30 nodes is covered only by the exported sync logic test, not by a visual browser session.

**Next step:** run a browser pass on the branch, then merge review.
