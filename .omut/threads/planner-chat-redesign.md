---
status: done
updated: 2026-12-03
by: codex/gpt-6
---
# Planner chat and proposal cards

Implemented states 5 and 6 of the chat redesign on `redesign/planner-chat` from main. The desktop and phone planner use the same chat selector, new-chat control, model picker for new chats, cyan planner turns, progress line and proposal cards. Cards show server-validated node details and dependencies, including output references. Invalid drafts keep their error list and a same-session repair action. The latest proposal is attached to the turn that produced it, with a transcript match for older saved chats.

The existing canvas placement and hash-checked launch paths are used by the new controls. The read-only node summary can describe a parseable invalid draft while the launchable spec and merge base keep their existing meaning.

## Verification

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked` passed. The Rust tests cover reply-to-card association, invalid previews, inferred dependencies and both proposal-base cases. One full-suite run hit `DirectoryNotEmpty` in the interrupted-run test fixture cleanup.
- All eight `web/*.test.mjs` suites passed. The planner suite covers fence handling, old snapshots, repair routing and launch payloads, and retention of existing canvas edits.
- Headless Chromium against a local server with a scripted Codex harness passed at 1280 × 800 and a 320 × 720 touch viewport. The walkthrough covered switching and creating chats, model selection, live progress, valid and invalid cards, same-session repair, manual edit preservation, stale and consumed hash conflicts, and phone graph navigation when placing or launching a proposal or opening its run.

Live-provider behavior and physical phone interaction remain unverified.
