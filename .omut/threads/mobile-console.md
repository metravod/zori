---
status: active
updated: 2026-12-02
by: claude-code/opus-5.5
---
# Phone layout for the console (contract)

**Goal:** a narrow mode (≤768px) for the console. It reuses web/ components and leaves desktop unchanged. Mockups: Inbox, Run (vertical DAG), Node (transcript + steer). Branch `feature/mobile-console`.

**Where we got:** shell (step 2) and screens (step 3) are implemented on the branch. Left: a real-device pass and the release-binary rebuild.

## Breakpoint, isolation, navigation
- `matchMedia('(max-width: 768px)')`, with a change listener, sets `S.narrow`. `App` returns `<Phone>` (new `web/phone.js`) when it is set; otherwise the desktop tree renders untouched. Every phone rule is scoped under `.phone`, with no bare `@media`. Desktop code may gain only optional props (default off), exports, `ph-x` classes and the `bell` icon.
- `index.html` viewport gets `viewport-fit=cover`, so `env(safe-area-inset-*)` works. This is inert on desktop.
- State: `S.m = { tab, stacks }`. Tabs are `inbox|runs|launch|planner|fleet`. Each tab has a stack of `{v:'run'|'node'|'compare'}`. The node id is `S.sel[0]` (via `select`), the run is `S.runId` and compare is `S.compare`, all existing state.
- Push: Inbox card → node. Runs list → `openRun` → run → card → node. Back crumb and swipe-back pop through `history.pushState`/`popstate`; the handler compares stack depth with `history.state.depth`, because `openRun` also writes `location.hash`. Tapping the active tab pops to its root. Switching tabs keeps each tab's stack. If the node vanishes from `nodes()`, its entry is popped.
- Tap targets: under `.phone`, `.btn`, `.ib`, tabs and tab-bar items get `min-height: 44px` (CSS only).

## Shell (step 2)
| Element | Reuses | Kind |
|---|---|---|
| Top bar: `ZORI▌` | `.logo` markup from `Top` | CSS |
| Host: `● devbox` | `s.conn` dot (or the harness check, as in `StatusBar`) + `location.hostname` | branch |
| Bell + count → Inbox tab | `attention().length` (the desktop strip badge); new `bell` path in icons.js | branch |
| Tab bar: Inbox(badge)/Runs/Launch/Planner/Fleet | icons `inbox runs play planner fleet` | branch |
| Inbox title + summary `N runs active · M agents working · K failed` | `S.runs` with status running, minus chats; working/failed from `S.snap` (open run only) | branch |
| Question card (border gray) | `attention()` kind question; `flow_name`; `n.id · hz pill · model`; `q.options` → buttons (Yes/No only if offered); `Answer…` → `Reply`; `answer()` | branch (`PhoneInbox`) |
| Failed card (red) | `exit_code`, `nudges.length`, `dur(runSecs)`; Rerun = `rerun`; Rerun on… = `RerunMenu` list; Log → node screen, Transcript tab (stderr) | branch |
| Planner proposal card (cyan) | `S.chatSnap` proposal, `tasks.length`, title = `chat_title` of `S.chat`; Review → Planner tab; Reject → new `rejectProposal(p)` in store.js → existing `POST /api/runs/:id/reject-proposal {node:'chat'}` | branch + store action |
| Stale card (purple) | `attention()` kind stale, node ids + hz pill; `rerunStale()` | branch |
| Card border = status | `.st-*` `--c` on the card border | CSS |
| Runs tab root | `Runs` panel full-screen; row → `openRun` + push run | CSS + nav |
| Launch tab | `Pipelines` full-screen; `openPipeline` → push run (draft DAG) with `Run flow (n)` = `runDrafts()` | CSS + nav |
| Planner tab | `Planner` full-screen; on phone, "Place on canvas" also switches to Runs→run | CSS + 1-line branch |
| Fleet tab | `Fleet` full-screen; edit/save works. `addCentered` needs `canvasApi.el` (null on phone) → fall back to `addNode` at a `freeSpot` | CSS + branch |
| Panel ✕ buttons (`right:null`) | add class `ph-x`, hidden under `.phone` | CSS |

## Screens (step 3)
| Element | Reuses | Kind |
|---|---|---|
| Run title | `Title` (read-only for runs, editable for drafts) | reuse |
| `● running · 12:41 · 3/6` | `Top`'s `done/ns`, `elapsed`, `clock`; extract `runMeta(s)` shared with `Top` | branch |
| Stop run | `stopRun()`, shown if any `liveNode` | reuse |
| `…` sheet | Rerun stale (n), Run n new, project folder (`FolderPicker`) from `Top` | branch |
| Vertical DAG | `levels()` (graph.js) groups `nodes(s)`; one flex row per level, siblings side by side, horizontal scroll if >3 | branch |
| Cards | `Card` (export from canvas.js) + prop `flow`: no `left/top`, ports, card-tools or drag; tap → `select` + push node; harness as `hz` pill; `activityOf`; `Spark` kept | branch in Card + CSS (static width) |
| Connectors | level bus between rows: `busGeometry()` gives stem/drop/bar percentages (slots are equal-width, gapless), CSS draws them | branch + CSS |
| `Compare N` | largest group of non-draft nodes sharing `depends_on` (≥2, cap 4, as `siblings`) → `set({compare})`, push compare; `Compare` full-screen, columns stacked | branch + CSS |
| Node: `< parser-review` | back crumb = label of the previous stack entry | branch |
| Title, `hz · model · ● status` | `NodePanel` header with prop `phone`: no prev/next/✕ | branch in NodePanel |
| Tabs Transcript/Output/Brief | `NodePanel` tabs; phone order follows the mockup | branch (array) |
| Transcript, final report | `Transcript`, `Report`, `Collapse` as they are | reuse |
| ASK answer | `AskBox` atop Transcript; composer placeholder `› answer` → `answer()` | reuse |
| Stop node / Rerun / Rerun on another model | `stopRun(id)` (live only), `rerun(id)`, `RerunMenu` alternatives with a `split` prop (two buttons, menu opens upward) | branch in RerunMenu |
| Sticky steer composer + ↑ | `.steer` textarea `rows=1`, round send; `steer()`; `canSteer` unchanged; `kbd` and Compare hidden | CSS + small branch |
| Tab bar on node screen | shell; the origin tab stays active | shell |

## Skipped (no data in the API, or out of scope)
- **Cross-run inbox.** The mockup's per-card run name and global counts need nodes from all runs. `attention()`, `answer()` and `rerun()` are bound to `S.runId`, and `RunSummary` has only `status`/`nodes`. Getting them needs N snapshot fetches or a backend field, so the inbox covers only the open run (`boot` opens the latest running one). Operator decision, 2026-12-02.
- **"tailnet" network label.** The server exposes no host or network name, so the phone shows `location.hostname`. No backend change.
- **Proposal mini-graph.** Decorative; the card text carries the content.
- **"2 inputs changed" on stale.** There is no per-input change record; the card shows "upstream changed" (`activityOf`).
- **Structured transcript rows** (read / run … 3 failed / Reasoning / Edit with diff). `Turn` is `{role,text,ts}`, with no tool events, reasoning or diffs. The existing markdown transcript renders instead.
- **Exact per-edge wires.** The level bus does not show which parent feeds which child; inputs are listed on the Brief tab.
- **`wd 0` always visible.** `Card` shows nudges only when >0; desktop rule kept.
- **Steer while running.** D12/server allow steer only once a node settles; the composer stays disabled with a hint, as on desktop.
- **Canvas editing on phone** (drag, wire, double-click add, ⌘K, Timeline, Logs, Artifacts): not in this pass.

**Verified:** web suites green (graph 16, md 48, phone 56, settings 34 = 154). Step 3 headless-Chromium walk at 390×844 against a real `zori ui` with a 5-node probe flow (brief → reviewer/checks/audit → join): level rows `[brief] [reviewer, checks, audit] [join]`, 2 connector buses, no visible button under 44px on the Run screen, card → Node (crumb = run name, tabs Transcript/Output/Brief), browser back → Run, Compare 3 → stacked columns, Open → Node (crumb "Compare"), Compare ✕ → Run, `…` sheet; resizing to 1440px brings back the desktop canvas with ports, tool bar and wires. API shapes were read in src/ui/runs.rs, state.rs, proposal.rs and router.rs.
**Not verified:** no real phone or iOS Safari (safe-area, soft keyboard over the sticky composer); no pixel diff of desktop against the pre-branch build, only a visual check. The ASK path was not driven in the browser (the probe harness asks nothing); it reuses the desktop `AskBox`/`answer()` unchanged. Full `cargo test` still has the unrelated `devin_activity_reaches_running_node_without_polluting_its_reply` timeout (266/267 pass).
**Open:** none.
**Next step:** a device pass on a real phone over the tailnet; then merge review.

## Review fixes — Verified / Not verified
Verified: web unit suites pass (graph 16, md 48, phone 57, settings 34); all web/*.js parse.
Fixed: split Rerun menu tap-away scrim; flow-card Retry 44px; Fleet .g-click 44px min; shared `inputKey` (graph.js) for siblings/compareGroup; Compare `keepOpen` prop replaces the callback-identity check; openPhonePipeline guards on the launch tab; host dot neutral until boot loaded (`hostLoaded`); boot() awaits refreshRuns (also fixes the pre-existing cold-start auto-open race, desktop too).
Not verified: none of the CSS/UI changes were re-run in a browser (scrim stacking inside the phone node screen, the 44px sizes, the Fleet header layout); no real-device/iOS check; the boot() change on desktop was not exercised live.
