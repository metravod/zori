---
status: active
updated: 2026-12-04
by: codex/GPT-6
---
## Migration update, 2026-11-26

The prototype now ships from `web/` with live API data and graph editing under the amended D12. See the [guide](../../docs/guide.md). Browser verification with real planner agents remains in the [console verification thread](console-verification.md).

# Console UI redesign: from config editor to supervision surface

**Goal:** Make the console serve zori's "why" — comparing how several agents handle one brief and supervising them — instead of being a form-driven DAG editor. Agents make "control panel" UI (forms, selects, manual wiring) less needed; they make supervision and judgment UI (see many parallel things, compare, decide, intervene) more needed.
**Where we got:** Audit from screenshots of `zori ui` 0.2.2 at 1440×900 (empty console, the `omut-review` run, an opened node):
- The top two bars are mostly form fields (Pipelines/Runs selects, name, launch directory, ＋ Task, Template, Run); the empty state is a "draft / coddy" node and an unprompted "Chat with the supermodel".
- Node cards show a status dot, harness/model, a clipped prompt and "1 turn"/"exit 1"/"stale" — no elapsed time, current activity, cost or failure reason.
- The inspector takes ~46% of the width even when empty; the graph is squeezed left.
- Runs live in a dropdown: no history list, no durations or outcomes, no run-to-run comparison.
- The transcript is one markdown wall; tool calls, reasoning and the final report are not separated.
- There is no comparison view at all, although comparison is the project's stated purpose.
- The whole UI is one `web/index.html` (3443 lines, 171 KB); see D14.
**Proposed order:**
1. Compare view — pick sibling nodes on the same brief: side-by-side final reports, time, turns, tokens/cost, watchdog interventions, exit; per-agent file diffs once [worktrees](worktree-isolation.md) land; "use this result" passes it downstream.
2. Attention inbox — questions, failures, stale nodes, pending approvals (D12) in a persistent zone, plus tab-title badge and system notification. Today `#inbox` hides in the header.
3. Live node cards — timer, last-activity line (last tool call), status as the whole border colour, failure reason on the card; a timeline/Gantt view of a run.
4. Intent-first layout — start screen is one "what to do, in which folder" input that the planner turns into a graph; name/cwd/Template move to a secondary menu; runs become a history sidebar; the inspector collapses when nothing is selected.
5. Structured transcript — collapsible tool-call and file-edit blocks, highlighted final report, in-run navigation; Cmd+K and keyboard navigation on the graph.
**Verified:** Only the audit above; no UI code changed.
**Not verified:** Whether the run/state API already exposes timings, token counts and last activity per attempt for items 1 and 3.
**Open:** D14 (front-end foundation) gates items 1–5. The owner is trying an external UI generator on a mock-up prompt first.
**Next step:** see the 2026-11-26 prototype v2 section below.

## 2026-11-26: layout mockup (branch `feature/console-ui-mockup`, from main)

`ui-mockup/` in the repo root — a static mockup of the overall layout from the
owner's two references: left sidebar (run history, saved pipelines), center
(run header with the agent's pending question, DAG with statuses, agent cards
showing time/calls/cost/tokens and per-node actions, Gantt timeline with
retry segments and watchdog-nudge ticks), right column (attention inbox:
question / failed / approval with actions, final report with "use as result").
Clicking an agent card swaps the right column to the agent detail: collapsible
tool-call/reasoning items, file-edit diff, final report, steer box.

It is deliberately built as **native ES modules, no bundler, no dependencies**
(D14 option A in practice) and is not embedded in the binary — only
`web/index.html` is (`include_str!` in `src/ui.rs`). Fake data in
`ui-mockup/data.js`, shaped like a run/state API payload.

**Owner clicks it and decides D14.** If option A holds: port the mockup's
module split into `web/` and wire it to the real API, then item 1 (compare
view) and item 3 (live cards) land on that skeleton. If a framework wins, the
mockup still fixes the layout contract; the data.js shapes transfer as-is.
**Still open:** whether run/state exposes per-attempt timings, cost/tokens and
last activity (the mockup assumes it does).

## 2026-11-26: interactive prototype v2 (devin/opus-5.5)

The owner rejected the first mock-up's look and asked for an IDE (PyCharm)
style layout that keeps the Image-2 cards: tool-window buttons on the edges
open panels — left Runs / Pipelines / Fleet (harness × model) / Artifacts,
bottom Timeline / Logs, right Node (inspector + node chat) / Planner
(supermodel chat) / Attention inbox. Plus an interactive canvas: drag a
harness·model from Fleet and it materialises into a node (quick animation),
wires are pulled card-to-card on the canvas instead of edited in config.

`ui-mockup/` was rewritten on that brief (Preact + htm vendored, D14 accepted):
drop-to-node with auto-wire to a nearby upstream, wire by dragging a card's
output (cycle/duplicate refused), quick-add picker on double-click or on a
wire released in empty space, ⌘K palette, undo, Compare overlay, planner
proposal → "Apply to canvas", inbox answer/approve/retry-on-other-model,
steer box, Gantt of attempts with watchdog nudges.

**Verified:** headless Chrome via CDP at 1440×900: no console errors; Fleet
drop creates a draft, a drop right of `tool-design` auto-wires to it, a pulled
wire `evidence → devin` is added, planner proposal adds two wired drafts, an
inbox answer clears the question (title badge drops), "Run N new" starts them.
**Not verified:** a human clicking it; real API wiring; small screens.
**Open:** D12 says "no add-node" on a live run, while the prototype adds and
launches drafts inside the running run. Either the canvas adds nodes only
while composing a flow (and "Run" boots a new run), or D12 is amended. Waits
for the human.
**Next step:** owner reviews the prototype; then port it to `web/` against
`/api/runs/:id` + SSE, adding the EXTRA fields in `data.js` to `TaskNode`.

## 2026-12-04: node transcript lands the mockup's chat (devin/swe-2-high, branch `redesign/node-transcript`)

The node's conversation — item 5's "structured transcript" — implemented in
`web/` against the real API, interpreted through the existing zori design
system (no new colors, no framework, ES modules + Preact as before). The
transcript moved out of `panels.js` into `web/node-transcript.js`:
full-width turn blocks with a role gutter and colored left edge (human /
agent / planner, system dim) instead of bubbles; `#NN · HH:MM:SS` heads with
hover actions (copy, copy markdown, copy `id#NN`, fold); agent turns over
900 chars fold to a one-line preview with a size/lines chip; watchdog/zori
notes are compact expandable lines; the last agent turn of a done node is a
promoted final-report card; failures get a card with exit code, folding
stderr excerpt and the rerun menu inside. Live activity line while running
(including before the first turn), and a `↓ new output` jump pill when
content lands while scrolled up. The open question pins as an amber ASK
card above the composer with answer chips; the composer has answer
(amber), steer and disabled-with-hint modes. Node header gained the
colored harness·model pair and status pill; metrics row shows elapsed /
turns / size and attempts with the retry budget on the tooltip. Phone gets
the compact variant (seconds dropped, ~44px tap targets, one-line
composer). `canSteer`, retry, ASK, final-report detection and
session-resume steering are unchanged.

**Verified:** `web/node-transcript.test.mjs` 46 cases (all pure
derivations); the other seven web suites pass; `cargo fmt`/`check` clean;
Playwright e2e (`.omut/local/e2e/node_transcript_e2e.py` + a fake `probe`
harness) passes 38/38 checks on desktop 1440 and a 390×844 phone context —
header, tabs, fold/expand, report and failure cards, ASK chips, answer
mode, live line, disabled composer, jump pill and phone touch targets,
screenshots under `.omut/local/shots-nt/`.
**Not verified:** a human clicking it; the mockup's timeline/Gantt,
planner-chat and attention pieces are out of this branch's scope.
**Open:** fold threshold (900 chars) and stderr budget (4000 chars / 8
lines) are judgement calls; hover actions rely on `:hover`/`:focus-within`,
so on touch they appear after the first tap on the turn.

## Node transcript cross-family review, 2026-12-04

**Request changes.** The header, tabs, full-width rows and cards fit the existing console on desktop and phone. The inspector still uses the shared model picker, markdown renderer and session eligibility rule.

- **High — typed ASK can reach another node.** Type a reply on one waiting node, click Next to another waiting node, then submit. The isolated server accepted the first node's draft as the second node's answer. A rejected typed answer also clears the field. The composer now owns all free-text replies. Bind the draft and request to the displayed run, node and question, and clear the submitted text on success.
- **Medium — desktop retry menu clipping.** Expand stderr, scroll to the failure actions and open the alternate-model menu. Its options extend below the transcript viewport. The footer retry worked against the server, although its menu also extended beyond the right edge of a 1440px window. Test the actual options at both ends of the scroll area.
- **Medium — clipboard feedback and content.** On a folded markdown turn both copy and md wrote the full raw markdown. Expanded copy wrote rendered text and the reference button wrote the expected node and turn number. With the Clipboard API unavailable, the toolbar still announced success. Distinguish the actions in both fold states and report the write result.
- **Low — transcript labels.** Human turns match answers by text equality, so a later steer repeating an answer gets the answer tag. On a resumed run the size metric prefers the previous output over the current stream even though the tooltip describes live bytes.

Review fix `f2b5c4d` bounds long pinned questions, restores keyboard access to turn actions, sizes phone targets to 44px and tracks live activity. The follow-tail hook samples the old scroll position before rendering. A regression forces the new snapshot to arrive before the scroll event, which previously pulled the reader back to the bottom. The new opt-in browser test also covers the jump, pinned follow, keyboard and a 70-line ASK.

Verification used a disposable console and scripted harness. The existing 38 browser checks, the new Chromium regression, all eight web suites, Rust formatting and 305 library plus 5 CLI tests passed. The Brief model change and alternate-model retry persisted, and the Output tab matched the server reply. Physical safe-area and software-keyboard behavior remain unverified.

## Integration on feature/chat-redesign, 2026-12-04 (devin/swe-2-high)

Merged `redesign/node-transcript` (`426cb9b`), `redesign/planner-chat`
(`d48b7b9`) and `redesign/ui-polish` (`f2b3c6c`) into
`feature/chat-redesign` (worktree `zori-wt/chat-redesign-integration`),
based on main `825cdc6`. Not pushed, not merged to main.

Conflicts: `web/panels.js`, `web/phone.js`, `web/styles.css` (plus one
add-add in `styles.css` on the planner merge). Resolutions kept the
redesigned planner and transcript, took the polish branch's removal of
proposals from generic attention (inbox cards deleted on both
surfaces), and grafted its additions onto the new card: the `prop-live`
header mark (tooltip now "Planner proposes N nodes — ready/needs a
fix"), a `Placed` pill state, and a Reject action on proposed cards.

Integration fixes in `775ac84`:
- Node composer drafts are keyed by run/node/question (`nodeDrafts`),
  closing the review's high-severity blocker: a draft no longer
  follows the selection, and the field clears only after the send
  succeeds. `steer`/`answer` return success.
- The failure-card rerun menu opens upward; the composer footer menu
  is right-aligned so it cannot clip past the panel edge.
- Turn "copy" returns the shown text in both fold states; the toast
  reports real clipboard success or failure.
- `FlowProposal` test literal gained `preview`/`turn`; store tests
  cover steer→answer routing and the success contract (30 cases).

Verification: `cargo fmt --check`, `cargo clippy --locked --all-targets
-- -D warnings`, `cargo test --locked` (307 lib + 5 CLI; the
devin-activity test needs `CHISEL_PURE_ACP_STDERR` unset — an ambient
session value, pre-existing), all 10 `web/*.test.mjs` suites, and an
83-check headless-Chromium pass at 1440×900 and 390×844 against the
merged build (script adapted from the ui-polish review run, kept in
`.omut/local/e2e/`). Draft binding, transcript turns, pinned ASK,
proposal marks and lifecycle, timeline sticky headers and need-you
colour all checked with zero console errors.

Open from the reviews, unchanged: turn-tag classification by text
equality, the live-bytes tooltip vs previous output size, no merge of
`FlowProposal.base` (placement is add-only, so operator edits win —
product call), duplicated repair wording client/server, the two fence
parsers, real-device and real-agent flows.
