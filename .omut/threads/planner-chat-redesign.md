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

## Review (2026-12-03, devin/claude-opus)

Cross-family review of `7b03902`: approved with one fixup (`88ce3c8`). The desktop attention inbox counted nodes from `spec` (0 for an invalid draft) and offered a Place on canvas that silently did nothing; the phone inbox said "proposes 0 nodes". Both now use `proposalSummary` (preview count, names the validation failure), and only a valid proposal offers placement.

Verified: 306 lib + 5 CLI tests, all eight web suites, and headless Chromium against a fresh private-target build with a scripted transcript-chat harness at 1280 × 800, 390 × 844 and 320 × 720 (invalid card → auto-repair budget → Ask planner to fix → valid card, placement keeps an operator prompt edit, card stays on its turn after a plain reply, stale and consumed hashes 409, 44 px phone targets, no horizontal overflow).

Follow-ups, not blocking:
- `FlowProposal.base` is never read by the console: placement only adds new ids, so the agent's edits to existing nodes are dropped rather than merged. An invalid round also stores `base: None`, so the next valid proposal falls back to the shipped canvas as its base.
- "Ask planner to fix" builds its own repair wording in `store.js` instead of reusing `proposal::fix_instruction`.
- The live line could show `progress.activity` (last tool) the way node cards do; it shows only a status phrase and event count.
- Test hygiene: `devin_activity_reaches_running_node_without_polluting_its_reply` fails when `CHISEL_PURE_ACP_STDERR` is inherited (any run inside a Devin session), because zori honours an existing value by design.
- The shared `/srv/dev/cargo-target` can serve stale embedded `web/` assets across worktrees (`include_str!` fingerprints); build browser checks with a private `CARGO_TARGET_DIR` or set `ZORI_WEB_DIR`.
