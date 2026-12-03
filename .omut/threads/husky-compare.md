---
status: open
approved: 2026-12-03 by the operator, no changes
updated: 2026-12-03
by: claude-code/opus-5.5
branch: feature/husky
---
# Huskies and the Compare husky: implementation contract

This document is the contract for three implementers working in parallel. It contains no product code. The one exception is a shared fixture, [`tests/fixtures/compare-report.json`](../../tests/fixtures/compare-report.json): it is the resolved-report shape of §2.5, and B and C both build against it.

Integration branch: `feature/husky`, worktree `/srv/dev/zori-wt/husky`, cut from main `b88d14b`. Implementers branch from `feature/husky`. Merge order into it: **A → B → C** (see §6). Constraints: D14 (native ES modules, vendored Preact/htm, no npm or bundler); the CI bar is `cargo fmt --check`, `clippy -D warnings`, `cargo test` and `for s in web/*.test.mjs; do node $s; done`. Never push, never release, never touch main.

## 1. Husky: the named task preset

A husky is a preset of ordinary task fields with a name. **The runner learns nothing about huskies.** `husky:` is expanded into task fields when the flow is loaded. After expansion, the runner and validator see a plain `Task`. The only new runner behaviour is B's compare gate, keyed on the plain task field `view: compare` (§2.4), not on the husky.

### 1.1 Storage: `~/.zori/fleet.json`

There is no separate store. The existing file gets a second array, and `models` keeps its current meaning:

```json
{
  "models":  [ { "harness": "coddy", "model": "neuraldeep/kimi-k2.6" } ],
  "huskies": [
    {
      "name": "reviewer",
      "description": "Strict code reviewer on Opus, in the api checkout",
      "harness": "claude",
      "model": "opus",
      "cwd": "~/src/api",
      "skills": ["review-strict"],
      "out": "A numbered list of defects with file:line.",
      "args": [],
      "env": {},
      "view": null
    }
  ]
}
```

| field | type | rule |
|---|---|---|
| `name` | string, required | `^[a-z0-9][a-z0-9-]{0,39}$`, unique within the file |
| `description` | string, optional | one line, shown on the chip and in the planner brief |
| `harness` | string, optional | if set, must resolve to an **agent** harness (same check as fleet entries) |
| `model` | string, optional | requires `harness`, and that harness must `supports_model` |
| `cwd` | string, optional | absolute or `~/…`; `~` is expanded at expansion time, relative paths are rejected on save |
| `skills` | string[], optional | names only; resolved at plan time like task skills, **not** checked on save |
| `out` | string, optional | becomes the task's `out` |
| `args` | string[], optional | becomes the task's `args` |
| `env` | map, optional | becomes the task's `env` |
| `view` | `"compare"` or null | tells the UI how to render the node; an unknown value is rejected on save |

There is deliberately no `in` field: a husky is *who* does the work, and the brief stays per node.

- Loading follows the fleet's existing rules. A missing file means no personal huskies. A malformed file means empty models **and** empty huskies, with a warning. A single invalid husky entry in an otherwise valid file is dropped with a warning; the rest load.
- Saving is atomic (tmp + rename), as today. `PUT /api/fleet` takes `{ models, huskies? }`. **If `huskies` is absent, the stored huskies are kept**, so an old client saving models cannot wipe them. If present, the array replaces the stored one after validation. A validation error is a 400 with a plain message, as today.
- `GET /api/fleet` → `{ models, huskies: [<personal, as stored>], builtin_huskies: [<built-ins>] }`. The client merges the two by name (personal wins) to show the effective list. Each built-in carries `"builtin": true`.

### 1.2 Built-ins

These are compiled into the binary as Rust data in `src/husky.rs`, the same idea as the built-in `zori-config` skill. There is exactly one for now:

```json
{ "name": "compare", "builtin": true,
  "description": "Reads the outputs wired into it and maps which ideas all, some, or only one agent had",
  "harness": null, "model": null,
  "skills": ["zori-compare"],
  "out": "A short human-readable analysis, then exactly one ```zori-compare block as the zori-compare skill specifies.",
  "view": "compare" }
```

The `zori-compare` skill is a built-in skill too: `skills/zori-compare.md`, registered in `src/skills.rs` `BUILTINS` and `builtin_skill`. B owns it.

**Override:** a personal husky with a built-in's name replaces the built-in **entirely**. There is no field merge; this matches D10's skill shadowing. The UI marks it "overrides built-in". Deleting the personal one brings the built-in back.

### 1.3 Task fields and expansion

New `Task` fields in `src/config.rs`:
- `husky: Option<String>`. Kept after expansion as provenance, so the canvas shows the chip and re-expansion is a no-op.
- `view: Option<String>`. A plain task field, so a hand-written task can set `view: compare` without a husky.
- `harness` gets `#[serde(default)]`: an empty string means "no harness yet". The YAML and JSON shape otherwise stays the same.

Expansion is `husky::expand(flow: &mut Flow) -> Result<(), Vec<String>>`, a pure function over a resolved husky table, with `expand_with(flow, table)` as the test seam. For each task with `husky: X`:

1. If no husky named `X` exists (personal first, then built-in): error `task '<id>': unknown husky 'X' (known: a, b, c)`.
2. Fill fields. **Explicit task fields win.**
   - scalars (`harness`, `model`, `cwd`, `out`, `view`): the task's value if set (a non-empty string or `Some`); otherwise the husky's.
   - `model` is taken from the husky **only if the task's harness is empty or equal to the husky's harness**. A model from a different harness must never be grafted on.
   - `skills`: husky skills first, then task skills, de-duplicated.
   - `env`: merged per key; the task wins.
   - `args`: the task's if non-empty; otherwise the husky's.
3. This is idempotent: expanding an already-expanded task changes nothing (there is a test for it).

**Every place a `Flow` enters the system calls `expand` before validation.** These are the current sites, and A owns all of them: `src/main.rs` (both flow loads), `src/ui/runs.rs:270`, `src/ui/control.rs:447`, `src/ui/catalog.rs:210`, `src/proposal.rs:228`, `src/ui/proposal.rs:127`, and the JSON specs behind `/api/flows/{validate,save,boot}` in `src/ui/spec.rs`. Live-graph edits (`patch_graph` adding a node, rerun-with-fix `task`) expand the incoming task the same way. A greps for any site missed here. A run's `<run>/flow.yml` stores the **expanded** task with `husky:` still present, so a reloaded run stays the same even if the husky is edited later. A saved pipeline also stores the expanded task. Re-expansion is a no-op, so this is safe.

### 1.4 Harness-less validation

`validate_flow_spec` in `src/ui/spec.rs` (and therefore the proposal path, the CLI and boot) gets one rule, run after expansion:

- empty `harness` and `husky` set → `task '<id>': husky '<name>' has no harness — put a harness on it (pick a harness + model from your Fleet)`
- empty `harness` and no husky → `task '<id>': needs a harness`

The rule runs before connector resolution, so the operator sees this message rather than "unknown harness ''".

### 1.5 Planner brief

`husky::brief()` renders a section after the fleet's `brief()`, wired at the same call site in `start_chat`:

```
# Huskies (the operator's named presets)

Use one with `husky: <name>` on a task instead of restating its fields. Fields you set on the task win.
- **reviewer** — claude · opus · cwd ~/src/api · skills review-strict — Strict code reviewer on Opus…
- **compare** (built-in) — NO harness: set `harness:` and `model:` from the fleet — view compare — Reads the outputs wired into it…
```

A harness whose CLI is missing is marked `NOT installed` exactly as `fleet::brief_for` does. The section is omitted only when there are no huskies at all, and since the built-in `compare` always exists, it is always rendered. `skills/zori-planner.md` and `skills/zori-config.md` gain a short `husky:` / `view:` paragraph, including: "for compare, wire the nodes to compare into it with `depends_on`".

### 1.6 Fleet editor and canvas (UI)

- **Fleet panel** (`web/panels.js` `Fleet`): a segmented switch under the head, **Models | Huskies**, saved in local state. Models is today's panel, unchanged.
- **Huskies tab:** a list of chips (effective list, built-ins badged). Each chip shows the name and `harness · model`, or a dashed "no harness" tag, plus small skill and `view` hints. Chips drag onto the canvas through the same `track`/`DragGhost` path as `fleetDrag`, and click adds centered (`addCentered` semantics).
- **Edit huskies:** this mirrors Edit fleet. In edit mode each chip opens an inline form with the §1.1 fields. The harness and model fields are picked from the harness list and model catalog, with a "none" option for harness. There is a **+ New husky** button. For a built-in there is **Customize**, which copies it into a personal one with the same name; a personal override gets **Reset to built-in**. Save sends `PUT /api/fleet {models, huskies}`, and a server error is shown as is.
- **Canvas card:** a node with `husky` shows a small chip (icon + name) next to `harness · model`. A node with `view: compare` uses the `compare` icon. The node panel's Brief tab shows `husky:` read-only, plus a "detach" link that clears `husky` and keeps the expanded fields.
- Client-side expansion for drafts: `web/husky.js` exports a pure `applyHusky(task, husky)` with the §1.3 rules. A draft is created already expanded, with `husky` set, so the Brief tab shows the real fields. The server re-expands, which is a no-op.

### 1.7 Drop-and-harness flow

1. The operator drags or clicks a husky chip.
2. If the husky has a harness, the node is created at once (`addNode` with the expanded fields, id `uniqueId(<husky name>)`).
3. If it has **no harness**, the **"Harness this husky"** sheet opens over the canvas *before* any node exists:
   - The title is "Put a harness on `<name>`", followed by the husky's description.
   - It lists the **saved Fleet** (`s.fleet`) as harness · model rows. The pair chosen the last time is pre-selected; `localStorage['zori.husky.lastPair.<name>']` remembers it per husky.
   - If the fleet is empty, the sheet says "Your fleet is empty" and offers **Open Models** (switches the Fleet panel to Models). It does not offer the full catalog, because the fleet is the roster.
   - **Use** creates the node with that harness and model. **Cancel** or Esc creates nothing.
   - On the phone the same sheet is a bottom sheet with large rows.
4. Wiring on drop. **Compare husky** (`view: compare`): if 2 or more run nodes are selected, they become its `depends_on` and the node lands to the right of the selection's bounding box. Otherwise it follows the usual drop-snap (`from` = the nearest output). **Other huskies** use the usual snap.
5. A harness-less husky that reaches the server with no harness (hand-written YAML, or the planner) fails validation with the §1.4 message. The UI shows that error and points to the node's Brief tab, where harness and model can be set.

## 2. Compare husky: the agent protocol

### 2.1 Graph

`prompt` node → N agent nodes (different harnesses) → `compare` node (`depends_on: [the N]`, `view: compare`). The outputs arrive in the compare prompt as `# <dep id>` sections (existing `render_prompt` behaviour, nothing new). The `zori-compare` skill and the husky's `out` tell the agent what to do. The goal is to **show the difference**, not to judge who is right.

### 2.2 The reply

The reply is a human-readable analysis in markdown, a few paragraphs on what differs and why it matters. It contains no verdict on who is right, and the skill says so. After the analysis comes **exactly one** fenced block tagged `zori-compare`. If several are present, the last one wins.

````
```zori-compare
{
  "version": 1,
  "sources": ["claude-opus", "codex-gpt", "pi-kimi"],
  "ideas": [
    { "id": "i1", "kind": "shared",  "title": "Cache the model catalog per harness (~60s)",
      "summary": "Everyone wants a short-lived per-harness cache.",
      "quotes": { "claude-opus": "Cache the catalog result for 60 seconds keyed by harness id.",
                  "codex-gpt":   "Every request re-runs model discovery; add a TTL cache (60s) per harness.",
                  "pi-kimi":     "I would memoize the model list per harness with a short expiry, maybe a minute." } },
    { "id": "i3", "kind": "orphan", "title": "Move discovery off the request path",
      "quotes": { "codex-gpt": "Better: run discovery in a background task at startup and serve the last result." } }
  ]
}
```
````

**Schema (v1).** Both the parser and the skill text follow it:
- `version`: must be `1`.
- `sources`: the node ids of the `# <id>` sections the agent received, in the order received. They must equal the compare task's `depends_on` minus any optional dependency that produced no output. An extra or missing id is an error.
- `ideas`: 1–60 items.
  - `id`: `^[a-z0-9-]{1,16}$`, unique.
  - `kind`: `shared` | `partial` | `orphan`.
  - `title`: ≤ 80 chars, one line, a plain statement of the idea.
  - `summary`: optional, ≤ 240 chars.
  - `quotes`: an object mapping source id → **one** verbatim quote string.
- Kind and quote count must agree. `shared`: one quote for **every** source. `partial`: at least 2 and fewer than all sources (impossible with 2 sources). `orphan`: exactly 1.
- One idea per real idea. The same idea must not appear twice under different kinds.

**Quote rules.** These are written into the skill verbatim:
1. Copy the quote **character for character** from that source's `# <id>` section: a contiguous span, 1–3 sentences, at most 400 characters.
2. Do not paraphrase, translate, fix typos, join pieces with `…`, add or remove markdown, or quote across two sections.
3. Leading list markers (`- `, `1. `) and surrounding whitespace may be left out.
4. If a source states the idea only implicitly, quote the closest sentence that carries it. If no such sentence exists, that source does not have the idea; change the kind.

### 2.3 Parsing and anchoring (server)

A pure module, `src/compare.rs`:

- `extract(reply) -> Option<&str>` returns the body of the last ```` ```zori-compare ```` fence, using the same fence scan as `proposal::extract`. It also returns the reply text with the block removed; that is the `analysis`.
- `parse(block, expected_sources) -> Result<Block, Vec<String>>` checks the JSON and every §2.2 rule, collecting all errors.
- `anchor(quote, source_output) -> Anchor { match, score, start, end }`, trying three tiers in order:
  1. **exact:** the first `find` of the quote, then of the quote trimmed. `score` = 1.0.
  2. **normalized:** both sides are normalized with a byte-offset map back to the original text. Normalization lowercases, collapses every whitespace run to one space, strips `` ` * _ `` and leading list markers at line starts, maps curly quotes to `"` and `'`, and maps `– — −` to `-`. The first match wins. `score` = 1.0.
  3. **fuzzy:** over the normalized text, the best window of the quote's token length ±20 %, scored by token-level LCS ratio. It is accepted at `score ≥ 0.85`; ties go to the earliest window. The search is bounded at `quote_tokens × output_tokens ≤ 4e6`; above that bound fuzzy is skipped.
  4. Otherwise `match: "none"`, with `start` and `end` null.
- **Offsets are UTF-16 code units into the source's `output` string as served**, so the console can `slice` JS strings directly. `start` and `end` are half-open. They cover the original span, including any markdown inside it.
- No new crates. Any crate needs an explicit operator OK.

### 2.4 The compare gate (watchdog fix nudge)

`compare_gate` is a sibling of `proposal_gate` in `src/runner/run.rs`, called at the same point (a turn is final and accepted). It does nothing unless `task.view == Some("compare")`.

1. Find the newest agent turn in `node.turns` that contains a `zori-compare` block. If there is none and no earlier turn had one, the issue is "no block". If an earlier turn had one, this turn was a conversational answer, which is fine: stop, no nudge.
2. If the newest turn does carry a block, parse it and anchor every quote against the **current** `output` of each source node.
3. The issues are: no block on the first turn, parse or validation errors, and quotes with `match: "none"`. If there are any, `fix_rounds < MAX_COMPARE_FIXES` (= 2), and the session is resumable, append a System turn `[zori] compare block needs fixing — N quotes not found (round k/2)` and resume the **same session** with `compare::fix_instruction(...)`:

   > Your ```zori-compare block needs a fix. These quotes were not found verbatim in their source's output:
   > - idea `i4` "No test covers refresh=1", source `claude-opus`: "There is no test for the ?refresh=1 path."
   >
   > Copy each one character for character from the `# <source>` section it belongs to, or, if that source does not say it, drop the quote and change the idea's kind. Reply with your full analysis and the FULL corrected ```zori-compare block. Do not change ideas that were already anchored.

   Parse errors are listed the same way, one per line. If there was no block at all, the text asks for one.
4. When the budget is exhausted, or the session cannot be resumed, the node still settles **Done**. A compare node never fails because of its block. The report is served with whatever anchored (`state: "partial"` or `"invalid"`).
5. The state goes on `TaskNode` as `compare: Option<CompareMark { fix_rounds: u32, turn: usize, unanchored: u32, state: String }>` (skipped when None). The console therefore knows from the snapshot whether a report exists, without fetching it.

### 2.5 Resolved report: `GET /api/runs/:id/compare/:node`

The handler is in `src/ui/compare.rs` (new); the route is added to `router.rs`. It recomputes from the node's turns and the sources' current outputs. It caches in `<run>/tasks/<node>/compare.json`, keyed by (`turn`, sha256 of every source output) and rewritten on a miss. The cache is an optimisation, never the source of truth.

- `404`: unknown run or node.
- `400`: `node '<id>' is not a compare node (no view: compare)`.
- `200`: the shape of [`tests/fixtures/compare-report.json`](../../tests/fixtures/compare-report.json), which is canonical:

```
{ run, node, status,                        // compare node's TaskStatus, lowercase as in snapshots
  state: "ok" | "partial" | "invalid" | "missing",
         // ok: block valid, all quotes anchored; partial: valid, ≥1 "none";
         // invalid: block present but failed validation (ideas = whatever parsed, may be []);
         // missing: no block yet (node not run / still running / never emitted)
  error: string | null,                     // validation errors joined with "; " when invalid
  turn: number | null,                      // index in node.turns of the block-bearing turn
  analysis: string,                         // that turn's text minus the block ("" when missing)
  sources: [ { id, harness, model, status, output,             // full current output
               metrics: { secs, turns, attempts } } ],         // the old Compare's columns
  ideas: [ { id, kind, title, summary|null,
             quotes: [ { source, text, match: "exact"|"normalized"|"fuzzy"|"none",
                         score, start|null, end|null } ] } ],  // quotes in `sources` order
  unanchored: number,
  fixes: { sent, max },
  generated_at: unix-seconds }
```

- The server sorts `ideas` as shared first; then partial, by quote count descending; then orphan, grouped by source in `sources` order. Within a group the agent's order is kept. The UI may rely on this order.
- `sources` is always filled (in `depends_on` order), even when `state: "missing"`, so the window can show the reports while the compare node still runs.
- A Rust test deserializes the fixture into B's `Report` type and re-serializes it, so B cannot silently drift from what C renders.

## 3. Analysis window (UI)

`web/compare.js` is a new module. It exports `Analysis({ s, phone })` plus pure helpers that are unit-tested in `web/compare.test.mjs`:
- `groupIdeas(report)` → `[{ key: 'shared'|'partial'|'orphan:<src>', label, ideas }]`
- `segments(output, ranges)` → plain/mark runs for highlighting; overlapping ranges are merged, keeping the first idea's id
- `askText({ quote, source, question })` → the steer text in §3.4
- `metricsLine(source)`

The store key `compare` is **replaced** by `analysis: { node, idea: string|null, view: 'idea'|'report', report: srcId|null, chat: bool } | null`. `openAnalysis(node)` / `closeAnalysis()` / `fetchCompare(node)` live in `store.js` (C). The report is re-fetched on open and whenever the compare node's `status`, `turns.length` or `compare.turn` changes in the snapshot.

### 3.1 Entry

- The compare node's chat area (`NodePanel`, desktop and phone) gets an **Open analysis** button (`compare` icon). It appears only when `n.task?.view === 'compare'`, and is enabled once the node is not a draft. With `state: missing` the window still opens and shows the sources.
- The canvas card of a compare node has the same icon button, replacing the old "Compare with siblings" button.
- There is no other entry point: no top-bar Compare, no palette entry, no "N selected · Compare".

### 3.2 Desktop layout

A full-window overlay above the stage (`position: fixed; inset: 0`), closed with Esc or ✕.

```
┌ header: ◈ Compare · <node>   [● claude-opus claude·opus 3m32 2 turns 1 att] [● codex-gpt …] [● pi-kimi …]   ⚠ 1 unanchored  ✕ ┐
├ LEFT 320px (resizable) ───────┬ RIGHT field ────────────────────────────────────────────────────────────────┤
│ Shared by all (1)             │ tabs: [Ideas] [claude-opus] [codex-gpt] [pi-kimi]                           │
│  ● Cache the catalog…  ●●●    │  Ideas view: the selected idea's title + summary, then one pane per quote,   │
│ Shared by some (1)            │  stacked vertically, equal height (min 160px), each independently            │
│  ◐ Lock held across…  ●●○     │  scrollable: pane head = source id · harness·model · "full report ↗";        │
│ Only codex-gpt (1)            │  body = that source's full output (raw text, pre-wrap) with the quote <mark>ed │
│  ○ Move discovery off…        │  by kind colour and scrolled to centre. "none" → a dashed box with the quote  │
│ Only claude-opus (1)          │  and "not found in output". No idea selected → the analysis text (markdown).  │
│  ○ No test covers… ⚠          │  Report view: one source's full output with ALL its anchored quotes marked;  │
│                               │  click a mark → select that idea (switches to Ideas view).                    │
├───────────────────────────────┴───────────────────────────────────────────────────────────────────────────────┤
│ ▴ Chat (5 turns)  — collapsible, collapsed by default, up to 40% height: the compare node's Transcript          │
│ [ quote chip ✕ ] [ Ask the compare agent…                                              ] [Send ⌘↵]            │
└───────────────────────────────────────────────────────────────────────────────────────────────────────────────┘
```

- **Idea list:** shared → partial → one "Only `<source>`" group per source (in `sources` order, empty groups hidden). Each row shows a kind glyph, the title, one dot per source (filled when that source carries it) and ⚠ when any of its quotes is `none`. Clicking selects the idea. ↑/↓ move and Enter selects. With `state: invalid` a red banner shows `error`; with `missing` the list says "No analysis yet" plus the node status.
- **Header strip:** this keeps the old metrics. Each source is a chip with status dot, id, `harness·model`, time, turns and attempts. The figures are live from the snapshot when available, otherwise from `sources[].metrics`. Clicking a chip opens that report.
- **Raw text, not markdown, in source panes.** Offsets index the raw output, and rendering markdown would break the mapping. The analysis text (no offsets) is rendered with `md.js`.
- **Ask on selection:** a `selectionchange` or `mouseup` inside a source pane, the analysis or the chat shows a floating **Ask** button by the selection. Clicking it puts the selection into the input as a quote chip, with its source: the pane's source id, `<node> analysis`, or `<node> chat`. The input sends a steer to the **compare node's own session** (`POST /api/runs/:id/steer {node, text: askText(...)}`). Without a quote chip the input sends the plain text. Sending is disabled, with the reason as placeholder, while the node cannot be steered (the same `canSteer` rule as `NodePanel`). If a question is parked (`Waiting`), the input answers it instead, as `NodePanel` does.

### 3.3 Phone (≤768px)

- Opened from the phone node screen's **Open analysis** button, it pushes `{ v: 'analysis', node }` on the current tab's stack; `'analysis'` replaces `'compare'` in the allowed nav entries and the crumb label.
- Screen: the header has back plus a horizontally scrollable metrics chip strip, then a segmented control **Ideas | Reports**.
  - **Ideas:** the grouped list full-width. Tapping an idea pushes `{ v: 'analysis', node, idea }`, which shows the idea title, then the panes stacked vertically, each `max-height: 55vh`, scrollable, auto-scrolled to its mark.
  - **Reports:** source chips, then one full output with all marks; tapping a mark opens its idea.
- The sticky bottom composer is the same as the phone `NodePanel` composer. A **Chat** toggle above it opens a bottom sheet with the compare node's transcript.
- Ask on touch: on a non-empty `selectionchange` inside a pane, a fixed **Ask** pill appears above the composer. It does not float at the selection, because the native callout covers it.

### 3.4 Ask steer text

```
> <selected text, every line prefixed with "> ">
— from `<source>`<" output" | "" for analysis/chat>

<operator question>
```

## 4. What is removed (C)

All of the old UI-only Compare goes: no shims and no hidden code paths.
- `web/app.js`: the `Compare` component, `PHONE_PARTS.Compare` (replaced by `Analysis`), the top-bar Compare button, the status-bar "N selected · Compare", the palette's "Compare selection", and `compare: null` in the Escape handler (it now clears `analysis`).
- `web/canvas.js`: the card's "Compare with siblings" button (replaced per §3.1) and `siblings()`, including its imports in `app.js` and `panels.js`.
- `web/graph.js`: `inputKey` and its comment.
- `web/panels.js`: NodePanel's compare button, and the "Shift-click several to compare." hint.
- `web/phone.js`: `compareGroup`, `openPhoneCompare`, the "Compare N" button, the `'compare'` nav entries, crumbs and the visibility check (replaced by `'analysis'`), and the `inputKey` import.
- `web/phone.test.mjs`: the `compareGroup` cases and the `compare` crumb case (rewritten for `analysis`).
- `web/store.js`: the `compare` state key (and its resets in `openRun` / `newCanvas` → `analysis`).
- `web/styles.css`: `.compare`, `.cmp-*`, `.pr-compare`, `.phone-compare`.
- Docs: `docs/guide.md:101` (sibling Compare) is rewritten for the compare husky, and the README's [Planned](../../README.md#planned) bullets for Compare and the kennel move to shipped wording. This is **done by the integrator after the C merge**, not by A, B or C.

The `compare` icon stays; it is reused.

## 5. Ownership split

Every implementer works only on their branch, in their worktree, branched from `feature/husky`. Each commits on their own branch, never pushes, and merges nothing; the integrator merges. Shared files are **hunk-scoped**: touch only your listed region, and add CSS only in your own marked block at the end of `styles.css` (`/* ── husky (A) ── */`, `/* ── analysis (C) ── */`).

### A: fleet huskies (Rust + Fleet/canvas UI)
- Branch `feature/husky-fleet`, worktree `/srv/dev/zori-wt/husky-fleet`.
- **Owns:** `src/husky.rs` (new: types, built-ins, load/save via fleet, `expand`, `expand_with`, `brief`); `src/fleet.rs` (`FileShape.huskies`, the keep-on-absent PUT rule); `src/config.rs` (`Task.husky`, `Task.view`, `harness` serde default); `src/lib.rs` (mod line); `src/ui/catalog.rs` (`get_fleet` / `put_fleet`); `src/ui/spec.rs` (§1.4 rule + expansion of JSON specs); every expansion call site in §1.3; the `start_chat` brief wiring; the `husky:` paragraphs in `skills/zori-planner.md` and `skills/zori-config.md`; `web/husky.js` (new: `applyHusky`, `effectiveHuskies`, `validateHuskyDraft`, the Harness sheet); `web/husky.test.mjs` (new); `web/panels.js` (the `Fleet` section only, lines 43–131 today); `web/store.js` (fleet/husky loading and saving, `addNode` accepting a husky); `web/canvas.js` (the `Card` husky chip only); the `src/ui/router.rs` embed line for `husky.js`; the A block in `styles.css`.
- **Tests:** expansion rules, including model-from-another-harness and idempotence; override of a built-in; harness-less validation wording; the fleet file round-trip with and without `huskies`; PUT without `huskies` keeps them; the brief lists the built-in compare as harness-less; `applyHusky` and the draft validation in the web suite.
- **Does not touch:** the compare gate, the report, NodePanel, or the old Compare code.

### B: compare server (skill, parser, anchoring, nudge, endpoint)
- Branch `feature/husky-compare-server`, worktree `/srv/dev/zori-wt/husky-compare-server`.
- **Owns:** `skills/zori-compare.md` (new: the §2.2 schema and quote rules, verbatim); `src/skills.rs` (built-in registration); `src/compare.rs` (new: `extract`, `parse`, `anchor`, `fix_instruction`, `Report`, `build_report`); `src/lib.rs` (mod line); `src/state.rs` (`TaskNode.compare` / `CompareMark`); `src/runner/run.rs` (`compare_gate` and its call next to `proposal_gate`); `src/ui/compare.rs` (new handler); `src/ui.rs` mod line; `src/ui/router.rs` (the route line only); and tests in `src/compare.rs`, plus `src/runner/tracked_tests.rs` for the gate.
- **Depends on A for `Task.view`.** Until A merges, B adds `view` to `Task` with exactly A's definition (§1.3: `#[serde(default, skip_serializing_if = "Option::is_none")] pub view: Option<String>`). The integrator keeps A's hunk on merge.
- **Tests:** each anchoring tier, including a multi-byte quote with a UTF-16 offset check, and a fuzzy accept vs. reject at the threshold; every parse rule (sources mismatch, kind/count, duplicate id, last block wins); a gate test showing that an unanchored quote → a resume with the fix text → a corrected block → `state: ok`, and that an exhausted budget still means Done; the fixture round-trips through `Report`; the endpoint returns 400 for a non-compare node and `missing` before the first block.

### C: analysis window UI (from fixture JSON)
- Branch `feature/husky-compare-ui`, worktree `/srv/dev/zori-wt/husky-compare-ui`.
- **Owns:** `web/compare.js` (new) and `web/compare.test.mjs` (new); the `src/ui/router.rs` embed line for `compare.js` (a different line from B's route); everything in §4; `web/store.js` (`analysis` key, `openAnalysis`, `fetchCompare`); `web/panels.js` (NodePanel only: the Open analysis button and removals); `web/canvas.js` (Card's compare button and the `siblings` removal); `web/app.js`; `web/phone.js`; `web/phone.test.mjs`; `web/graph.js`; the C block in `styles.css`.
- **Works from the fixture.** Until B's endpoint exists, `fetchCompare` falls back to `/web/fixtures/compare-report.json` **only** when `?fixture=compare` is in the URL. The fixture is served by a temporary entry that C adds in `router.rs` behind `cfg(debug_assertions)`. Without that flag the code shows the real error. The integrator removes the fixture path after B merges, if C has not already done so.
- Until A merges, "is compare" is `n.task?.view === 'compare'`; C can set `view` on a draft by hand to test.
- **Tests:** `groupIdeas` order and grouping (the fixture gives 1 shared, 1 partial, 2 orphan groups); `segments` (overlaps, `none` skipped, a UTF-16 slice with `—`); `askText`; phone nav `analysis` entries and crumbs; a headless-Chromium walk at 1440 and 390×844 against the fixture is expected, but not in CI.

## 6. Integration (the integrator, on `feature/husky`)

1. Merge A and run the full CI bar.
2. Merge B, resolving `Task.view` in favour of A's hunk, and run the CI bar.
3. Merge C, resolving the two `router.rs` lines, and run the CI bar.
4. Drop the fixture fallback if it is still present.
5. Live smoke through `zori ui`: echo or a real harness for 2–3 sources, drop compare with the sources selected, harness it from the fleet, run, open the analysis, Ask on a selection, and check one unanchored quote triggering the fix round.
6. Update the docs per §4 and record the .omut log, brief and this thread.

## Open

- [x] A: fleet huskies on `feature/husky-fleet`
- [x] B: compare server on `feature/husky-compare-server`
- [x] C: analysis window UI on `feature/husky-compare-ui`. Chromium at 1440×900 and 390×844 verified chat entry, idea/report navigation, centered spike highlights, unanchored quotes, missing and invalid reports, selection attribution, steer/answer requests, and Back.
- [x] Integration, smoke, docs — head `57afb78`. Conflicts resolved per contract (`Task.view` → A's hunk; skill file → B; both CSS blocks; store imports union). Post-merge build fixes: dropped 16 doubled `view: None` in test constructors, added `husky: None` in `ui/compare.rs`, removed the `?fixture=compare` fallback and the debug fixture route. Live check (`zori ui` :8899): real run `brief(echo) → coddy/qwen3.8-27b + devin/swe-2-1-medium + opencode/big-pickle → compare(coddy/qwen3.8-27b)` — codex was rate-limited until 10:57 and claude's subscription is org-disabled, so they were substituted; report `state: ok`, 15 ideas (6 shared, 1 partial, 8 orphans), all quotes `exact`. Verified on desktop 1440 and phone 390: Metrics|Huskies switch, first-drop "Put a harness on compare" sheet (13 fleet pairs, bottom-sheet on phone), ≥2-selected drop auto-wiring, card icon + NodePanel "Open analysis", grouped idea list, stacked panes with marks scrolled into view, report marks → idea, Ask pill → quote chip → `/steer` with the §3.4 text (agent answered conversationally; mark stayed `turn: 0, state: ok`), collapsible chat, Esc/back. Fix gate exercised live via an echo-harnessed compare: skill example block parsed as invalid → System turn + same-session repair → Done with `state: invalid`, `fixes.sent 1/2`; endpoint 400s non-compare nodes and serves `sources` when `missing`. Docs rewritten (guide.md:101, README Planned → shipped). CI: fmt, clippy `-D warnings`, 295 lib + 5 CLI tests, all web suites.

## Review

- [x] Independent review against main and this contract — head `63a3274`. Fixed one server defect (with a regression test): a from-scratch rerun/retry of a compare node ran through `reset_node`, which cleared session/output/exit but left `turns` and the `compare` mark. `build_report` scans turns from the end, so a rerun served the **previous** attempt's block as a fresh report; and `compare_gate` read `prior_fix` from the surviving mark, so after the first run exhausted `MAX_COMPARE_FIXES` a rerun started at the cap and gave the new attempt's first bad block **no nudge**. Fix (`src/runner/run.rs` `reset_node`): always drop the `compare` mark (its `fix_rounds` is the per-attempt budget and is `None` on every non-compare node), and clear `turns` for **compare-view nodes only** — an ordinary node's watchdog-retry notes ("exit 1") must survive the same `FirstRun` path, so the broad clear broke `watchdog_retries_a_failed_attempt_from_scratch` until it was scoped. Regression test `rerun_of_a_compare_node_resets_the_fix_budget_and_transcript` drives the compare-gate fixture through an exhausted run then a rerun and asserts the fresh attempt re-records its own 3-turn transcript and re-climbs the bounded budget (without the fix the rerun appends one un-nudged turn). CI green: fmt, clippy `-D warnings`, 296 lib + 5 CLI, all 6 web suites. **Verdict: go to merge.**
  Left for the operator (non-blocking, not fixed here):
  - **§2.5 optional-dep mismatch.** `source_ids` (contract-correct: excludes a failed/empty optional dep) disagrees with `render_prompt`, which feeds **every** dep — including a failed optional one — as a `# <id>` section, and the skill (`skills/zori-compare.md`) says "`sources` must list every `# <id>` section you received". An honest agent that lists it gets `sources must equal the fed dependency sections (unknown [x])`, spending fix rounds on a contract-correct block. Fix belongs on the prompt/skill side (skip the placeholder-fed optional dep in the `fed` loop, or tell the skill to omit a non-completed best-effort section), not in `source_ids`. Untestable without a model, so left as a decision.
  - **`web/compare.js:188` `else closeAnalysis()`.** The analysis effect closes the window when the node is absent from the snapshot. This is correct when the run switches, but if `s.snap` is transiently `null` (e.g. right after `openRun`) it can self-close a window that was just opened. The transient case is speculative and the safe guard risks the worse bug of a window that never closes for a deleted node — left as-is, watch it.
  - **Nits:** `compare.js:50` attribution suffix via `/ (analysis|chat)$/` drops the ` output` marker for a node id literally ending in " analysis"; `compare.js:16` an idea with no quotes is silently dropped (`byKey.get('orphan:undefined')`); `web/phone.js` `applyBack` keys off `S.analysis.idea` rather than the stack, so a Back edge can land on the report view.
- Verified clean (no action): old-Compare removals (§4, zero leftovers), `fleet.json` back-compat without `huskies`, husky expansion/override/idempotence and harness-less validation, the bounded nudge loop and "compare node never fails", the steer-with-quote path (`sendAnalysisMessage` → `/steer`, §3.4 shape tested), phone nav/crumbs, and D14 (no bundler; only `./`-relative imports; `router.rs` embeds `compare.js`/`husky.js`).
