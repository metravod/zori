---
status: active
updated: 2026-12-03
by: opencode/glm-5.4
---
# Console UI polish

**Goal:** four focused console fixes on `redesign/ui-polish`: vertically scrollable timeline lanes with synchronized node names, Fleet's visible Models copy renamed to Harness, a question-only amber Need-you state, and planner proposals separated from generic attention.

**Where we got:** implemented by devin in `8ac7fab`; cross-family review by opencode on top, head `da8ff2c` (not pushed, not merged). The timeline lanes scroller owns both axes, the names column follows by inverse transform and both header rows stay stuck; the Fleet tab and empty-fleet dialog copy say Harness; Need-you is neutral until an open ASK makes it amber, while failures stay ordinary inbox items; proposals no longer enter `attention()`, desktop and phone show a cyan planner mark, and `POST /api/runs/:id/place-proposal` records a hash-guarded `placed_at` marker so the mark survives reloads and clears after placement. Placement does not consume the proposal: Run and Reject remain, and the card stays in the transcript reading "placed".

**Review found and fixed** (three review-fix commits):
- Making the lane area scroll vertically also scrolled away the time axis and the "Node (N)" header, so a scrolled Gantt lost its scale — the very case the fix was for. The names header now sits outside the translated column, the tick header is sticky and opaque, and the now-line label sticks with it.
- The planner mark called every unplaced proposal "ready", including an invalid one with no Place button. Its tooltip now says "needs a fix"; the mark itself stays, since that proposal still waits on the operator.
- `docs/guide.md` still listed proposals as inbox items and described Fleet as "models and huskies".
- The opt-in `web/settings.e2e.mjs` had failed at its first fleet.json assertion since the husky release added `huskies` there, so nothing after it ever ran. Pre-existing on main; the expectation is fixed and the suite is green end to end on this branch.

**Verified:** `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (existing `tower-http` warning); `cargo test --locked --lib` 306/306 with no skip — the `devin_activity_reaches_running_node_without_polluting_its_reply` timeout devin saw did not reproduce; `cargo test --locked --test cli` 5/5; 8 web suites (`store` 23 after two new cases); `node --check` every `web/*.js`; `git diff --check`. Headless Chromium 159 against the real server with a scripted probe harness, 75 checks at 1440×900 and 390×844: 28-node timeline overflow, names and lanes within 0.5px of each other after programmatic scroll, wheel over the names column, 225% zoom with horizontal scroll, a lane click selecting its own node, stuck headers and the now-line label during a live run; Need-you neutral (`--dim`) with a failed run, amber (`--amber`) with an open ASK, back to neutral after the answer; a proposal absent from both inboxes, the strip dot, header label and phone dot appearing, clearing on Place, staying cleared after a reload with `placed_at` in `state.json`, a fresh proposal lighting it again and Reject clearing it; Harness copy on desktop and phone; no page or console errors. `web/settings.e2e.mjs` end to end on the branch.

**Not verified:** a real phone device; a real-agent planner flow (the planner here is a scripted probe); Firefox and Safari; the timeline with visible scrollbars (headless Chromium hides them, so the 9px a real scrollbar takes from the lanes viewport against the names column is reasoned, not seen).

**Open** (left for the operator, none blocking):
- An invalid proposal lights the planner mark but offers no Reject, so the mark stays until a newer proposal replaces it — the same stickiness the old inbox item had. Showing Reject for invalid proposals (the server already accepts it) or dropping the mark for them is a product call.
- "Place on canvas" stays the primary button on a placed card; a second click only toasts "Nothing new in the proposal" and still pushes an undo entry (pre-existing).
- A proposal persisted by an older build after it was placed has no `placed_at`, so it lights the mark once after the upgrade.
- Unrelated, pre-existing: `.harness-sheet` opens in the top-left corner on desktop because the global `margin: 0` reset removes the UA centering of `dialog`.

**Next step:** the operator looks at the branch in a browser (timeline with a long run, a planner proposal), then merge; decide the two proposal open points there or leave them for a follow-up.
