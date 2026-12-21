---
status: done
updated: 2026-12-21
by: agy/gemini-neon-high
---
# Zori Desktop Redesign

## Goal
Ship the Zori Desktop workspace redesign on top of the merged mobile console (`9585776`) in stages: `desktop-shell` → `neon-canvas` → `agent-panel` → `review-code` & `verify-ui` → `final-check`.

## Done
- **desktop-shell** (base `5721f64`, fast-forward merged `zori/zori-2dmobile-1797797460772/final-2dcheck` → `9585776`):
  - Adapted and applied `desktop-starter.patch` cleanly on top of the merged mobile `web/panels.js` and `web/styles.css` (without breaking mobile behavior).
  - Implemented desktop workspace shell in `web/app.js`, `web/desktop.js` (registered in `src/ui/router.rs` `WEB_FILES`), `web/store.js`, `web/canvas.js`, `web/icons.js`, `web/panels.js`, `web/styles.css`.
  - Shared selection/tab/centerView/focusCanvas contracts exported from `web/store.js` and `web/desktop.js`.
  - Added `web/desktop-focus.test.mjs` and `web/desktop-shell.test.mjs`.
- **neon-canvas**:
  - Upgraded card geometry to `300×146 px` (`15 px` radius) and synchronized `W/H`, `STEP_X=340`, `STEP_Y=200`, `DragGhost`, `hitNode`, `freeSpot`, `nearestOut`, `computeFitView`, zoom/reset, and `Minimap` across `web/graph.js`, `web/canvas.js`, `web/app.js`, `web/panels.js`, `web/store.js`, and `web/styles.css`.
  - Switched auto-layout to top-down levels with parallel branches side-by-side while preserving saved `pos` verbatim and detecting legacy horizontal graphs for clean port/edge routing.
  - Applied `#0D0E16` neon canvas palette, separated inner status contours (`done #45F6AA`, `running #FFBF4D`, `failed #FF607D`, dashed grey `pending`) from the `#B592FF` outer selection halo, upgraded card metrics/badges/activity priority/Retry/44-bar `Spark` (quiet when empty), animated active running edges while keeping `review`/`spawned_by`/`continues` relations and full `prefers-reduced-motion`, and aligned `Graph / List / Timeline` views.
  - Updated `web/graph.test.mjs` (66 cases), `web/store.test.mjs`, and added `web/neon-canvas.test.mjs` covering A1–A5.
- **agent-panel**:
  - Built the desktop right inspector around Chat/Settings/Artifacts: exact-leading-copy assignment dedupe, folded verdict/message context, open-question composer, draft isolation by run/node/question, detail retry and non-disruptive autoscroll; grouped settings with inherited permission modes and explicit save-vs-rerun/continue actions; truthful UTF-8 exports plus real non-empty run files from new scoped server artifact endpoints.
  - Updated Planner with the welcome/history/model composer and hash-guarded Place/Run/Repair/Reject behavior while preserving proposal bytes and preventing duplicate submissions.
  - Added `web/agent-panel.test.mjs` and `web/dialogue-desktop.e2e.mjs`; current gates are 64/64 web tests, both desktop/phone Chromium e2e scripts, clean diff checks, `cargo fmt --check`, `cargo check --locked` and full `cargo test --locked`.
- **final-check** (reconciled `review-code` & `verify-ui`):
  - Fixed `web/settings.e2e.mjs` for the redesigned `Settings` → `Edit settings` → `Run options` → `Rerun with changes` inspector flow; passes against the freshly built `zori` binary including `cwd` edit persistence across server restart.
  - Closed all `review-code` P2 artifact findings in `src/ui/runs.rs`: strengthened `artifact_symlinks_cannot_escape_the_node_directory` to use a valid attempt name (`r1`) and whitelisted file (`r0/out.txt`) so canonicalize/containment is genuinely exercised; returned 404 on 0-byte whitelisted files consistently with listing; opened with `O_NOFOLLOW` (Unix) + fd metadata check; detected binary non-UTF-8 content for `application/octet-stream` without corrupting raw bytes; added unit tests (`empty_whitelisted_artifact_is_not_found`, `artifact_content_type_handles_utf8_json_and_binary_bytes`).
  - Closed `verify-ui` canvas UX findings: added `adjustViewForResize` (`web/graph.js`) + `ResizeObserver` (`web/canvas.js`) so opening/closing the right inspector re-frames auto-fitted graphs cleanly without cutting off right-hand cards while preserving manual zoom/pan; wrapped `.desktop .cv-head` cleanly inside `calc(100% - 32px)` (`web/styles.css`); added regression tests in `web/neon-canvas.test.mjs`.
  - Verified full gates: `node --test web/*.test.mjs` (64/64), `dialogue-phone.e2e.mjs`, `node-transcript.e2e.mjs`, `dialogue-desktop.e2e.mjs`, `settings.e2e.mjs`, full A1–A10 Chromium matrix (16/16 PASS with refreshed screenshots in task `evidence/`), embedded `WEB_FILES` HTTP smoke without `ZORI_WEB_DIR`, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked --lib` (590 passed + 1 ignored), and `git diff --check`.

- **Released in v0.7.10 (2026-12-21):** integrated on `main` (`56b911f` + `841e7c7`, tag `v0.7.10`). Main CI (`50769113572`), Release (`50769114409`, four native targets + publish + `SHA256SUMS`) and Homebrew tap update (`50771788045`, commit `7eda10c`) are green; linux x86_64 archive checksum matches, extracted binary reports `zori 0.7.10`, and `examples/smoke-echo.yml` passed 5/5.

**Next step:** done (shipped in `v0.7.10`); physical iOS/Android/PWA verification stays tracked in [mobile-console.md](mobile-console.md).
