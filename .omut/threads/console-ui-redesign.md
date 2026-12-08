---
status: done
updated: 2026-12-08
by: agy/gemini-4-neon-medium
---
# Console UI & chat redesign

**Goal:** replace the initial single-file prototype with an IDE-style embedded console (D14: native ES modules, vendored Preact+htm, no bundler) and redesign node transcripts, planner chat, and timeline/inbox polish.

**Where we got:**
- **Console foundation (v0.3.0):** live canvas, IDE tool windows, drag-from-Fleet, wiring, ⌘K, timeline, inbox, and live SSE store.
- **Chat & polish redesign (v0.5.3):** integrated `redesign/node-transcript` (`426cb9b`), `redesign/planner-chat` (`d48b7b9`), and `redesign/ui-polish` (`f2b3c6c`) on `feature/chat-redesign` (`775ac84`) and shipped in `v0.5.3` (`7e074a5`). Full review/migration log is in git history (`bc03ef1:.omut/threads/console-ui-redesign.md`).

## Key fixes landed in integration (`775ac84`)
- **Node transcript (`web/node-transcript.js`):** full-width role-gutter turns, folding long turns/watchdog lines, promoted final-report card, failure card with folding stderr + upward rerun menu, pinned ASK with chips, follow-tail scroll with jump pill, compact phone variant.
- **Review blockers resolved:** composer drafts bound per run/node/question (`nodeDrafts`) so typed ASK replies cannot hit another node; failure/footer retry menus stay inside viewport; clipboard copy matches shown text in both fold states with honest toast feedback; planner proposals removed from generic attention in favor of cyan planner marks + hash-guarded `placed_at`.

## Verification
- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, 307 lib + 5 CLI tests, 10 web suites, and an 83-check headless-Chromium pass at 1440×900 and 390×844 with zero console errors.

## Non-blocking follow-ups
- Turn-tag classification still matches answers by text equality; resumed-run size metric shows previous output size despite live-bytes tooltip; `.harness-sheet` dialog top-left placement from global `margin: 0` reset; real-device iOS Safari and live multi-agent browser flows.
