# The console: `zori ui`

`zori ui` serves the console at `http://127.0.0.1:8787`: a canvas where you build graphs, launch and watch runs, talk to agents, and drive Crew teams. The console and headless `zori run` share one execution engine, so everything a run records is the same either way.

```bash
zori ui                      # reloads past runs, boot new ones from the page
zori ui examples/smoke-echo.yml --input prompt="…"
zori ui --bind 127.0.0.1:9000 --runs-root zori-runs --flows-root zori-flows
```

`zori ui` takes no flow and still works — it opens an empty canvas and reloads
every prior run under `--runs-root` (`zori-runs`). It binds local-only by
default; exposing it via `--public-url` or a non-loopback `--bind` requires
configured authentication (`zori auth set-password`, env credentials, or an
explicit `--no-auth` escape hatch for private networks). `--flows-root`
(`zori-flows`, created if missing) is where saved pipelines live.

## Layout

The console is laid out like an IDE: the graph canvas sits in the middle and
tool-window buttons on the edges open panels (click again to close, drag a
panel's edge to resize, **⌥1–⌥9** toggle them). The top bar shows the current
**project folder** — the default working directory for new nodes and planner
chats. Click it to change the folder at any time; the setting persists across
restarts. The centre switches between **Graph**, **List** and **Timeline** views.

| strip | windows |
|---|---|
| left, top | **New Pipeline** / **New Crew** buttons · **Teams** (active Crews and team templates) · **Pipelines** (run history and saved pipeline flows) · **Research** (Derby judge runs) · **Fleet** (**Harness** and **Huskies** tabs) · **Artifacts** |
| left, bottom | **Timeline** (attempts per node, watchdog marks) · **Logs** (status changes of this session) |
| right | **Node** (**Transcript**, **Brief** and **Artifacts** tabs; chat with that agent) · **Planner** (chat with the supermodel) · **Inbox** (questions, failures, stale nodes, spawn/iteration approvals) |

Each card is one task: its status colours the whole border, and it shows the
time spent, transcript turns, output size, watchdog interventions and the
agent's current output line. Coddy print-mode keeps its pipes quiet until the
final answer, so while it works the card reads its session store instead: the
live line names the newest tool call (`edit web/panels.js`) and the size grows
with the transcript. **⌘K** opens a command palette (commands, nodes,
runs, "add node: harness · model").

## Building on the canvas

Drag a harness·model from **Fleet** onto the
canvas: the chip turns into a card outline and drops in as a *draft* node.
Dropped just right of another card, it wires itself to that card. Pull a
card's **●** output onto another card to wire them; releasing on empty space
opens a picker for a new node there, and so does a double-click. An edge
carries data by itself — the consumer's prompt gets each input's result under
`# <id>`; `${steps.<id>.output}` in a brief places it explicitly instead.
Write each draft's brief in the Node panel, then **▶ Run**. Shift-click
selects several cards, ⌫ deletes, ⌘Z undoes local edits, **F** fits the view.

## Editing a live run

A live run stays editable the same way: drop a new node into a running
or finished run and **Run N new** adds it — it starts as soon as its inputs are
done and an execution slot is available. The run's `max_parallel` applies
to regular, manual and newly added tasks. Omit it to allow all ready tasks.
Wire, unwire or delete nodes that are not working; a finished node whose inputs
change goes stale. New nodes inherit the current project folder as their
working directory; change it per-node in the **Brief** tab. The edited graph is
saved as `<run dir>/flow.yml`, so a restart reloads it, and saved pipelines
are never rewritten.

## Steering, reruns and restarts

After a turn finishes, send a follow-up in the Node panel to resume the same
agent session (every built-in agent harness can resume; a custom text-only CLI
continues through `transcript_chat`, see [Harnesses](harnesses.md#adding-a-harness-the-personal-store)). A changed output
marks downstream tasks stale; **Rerun stale** refreshes them. A failed node offers **Rerun** on the
same or another fleet model, and the **Brief** tab reruns it with an edited
prompt or model. To switch harness or model while keeping the node's
workspace, rerun in `continue` mode (see [Console HTTP API](cli.md#console-http-api)).
Compare and Derby nodes open their own dashboards — see
[Compare and Derby](compare-and-derby.md).

When failure policy parks a node for failover, the card is `waiting` rather
than `failed` and its transcript carries a zori system turn with the failure
class and handoff state. The pending decision appears in **Inbox** through the
shared approval mechanism. The dedicated failover card shows the failure
class, attempt/handoff counts, one action per offered candidate, a Fleet picker
for another pair, **Retry same pair** when the server marks that retry useful,
and a confirmation before leaving the node failed. The same operations are
available through the CLI/API (see [Runtime CLI](cli.md#operator-commands)).
Downstream cards remain pending while the decision is open instead of being
skipped.

When a provider error names a reset time (`resets at …`, `resets in …`,
`try again in …`, or a 429 with a reset hint), the harness/model pair is
marked rate-limited until that moment. Every node on the pair — in any run
or Crew — shows an hourglass badge with the remaining time, and the badge
clears itself when the window ends.

The console persists run state on disk and reloads it after a restart; open any
earlier run from **Runs**. An open failover decision is restored with its
`waiting` node and pending downstream consumers rather than being crash-marked
stale. What each run keeps on disk is described in
[Runs on disk](runs.md).

## Planner

Open **Planner** (⌥8), pick the planner model from your fleet, then describe
the job (**⌘↵** sends). The planner receives the canvas and, when a run is
open, its node statuses and artifact directory, so the same conversation can
explain why a task failed. When it proposes a
graph, the Planner's strip button and header carry a cyan proposal mark —
a proposal is neither a question nor an Inbox item and never lights **Need
you**. The proposal card offers **Place on canvas** — new nodes land as drafts
next to what is already there, also inside a live run — or **Run as new run**.
Placing clears the mark and records the proposal as placed without consuming
it: the card stays in the conversation with Run and Reject still available.
Earlier conversations stay in the Planner's selector. The planner chat attaches
the built-in `zori-config` and `zori-planner` skills (see [Skills](skills.md));
which models it may propose comes from your [Fleet](harnesses.md#the-model-fleet).

### How a proposal becomes a run

The planner receives the selected skills, the installed harness inventory and a server-supplied instruction to return a proposal in chat. Zori's proposal endpoint requires an explicit run request before saving and launching the graph. The underlying agent CLI still runs with its configured tool and filesystem permissions.

1. **Discuss.** The model thinks out loud in plain text — steps, who does each,
   what feeds what, where things run in parallel. No YAML yet.
2. **Propose.** Once you've agreed on the shape, the model emits the graph as a
   single block tagged ` ```zori-flow ` (triple backtick + `zori-flow`, YAML
   inside — a plain ` ```yaml ` block is left as prose). The last such block wins.
3. **Validate — on the server.** zori parses the block and runs it through the
   *same* check a real boot uses (`plan` + `connectors::resolve`): unknown
   harness, a model on a harness that can't take one, a dependency cycle. The
   verdict is stamped onto the chat node as a **proposal** and the card appears in
   the chat — not in the transcript as text you'd have to copy.
4. **Auto-repair, bounded.** If the block is invalid, the server doesn't hand you
   a broken card and shrug: it sends a **system turn** back into the *same* agent
   session naming the failures and demanding the full corrected graph, capped at
   two repair rounds so a looping model can't spin the run.
5. **Run — you click.** A valid proposal parks with **Place on canvas** and **Run as new run**.
   Only your click launches it: the server re-parses the YAML it stored (never
   trusting what came back from the browser), re-checks the proposal's **hash**
   (so a graph validated a moment ago can't be swapped under your click for a
   different one — a fresh block carries a fresh hash and is refused), applies the
   missing-inputs gate, writes the flow to `--flows-root`, and boots it as an
   ordinary run. **Reject** drops the proposal.

## Self-update

Next to the logo the console shows its own version. When GitHub has a newer
release, the version lights up as a link with an **⌃**: click it and the
console downloads the release, checks it against `SHA256SUMS`, swaps the
binary and restarts on it in place — the page reloads when it is back, on the
same address. Agents still running stop as on a Ctrl-C restart and keep their
sessions; a confirm step appears first when something is running or drafted on
the canvas. Homebrew installs link to the release instead (`brew upgrade
metravod/tap/zori`). `GET /api/version` and `POST /api/update` are the same
two steps for scripts.

## Phone

Below 768px the console switches to a phone layout. **Inbox** collects the open run's questions, failures and stale nodes as cards you can answer or rerun with one tap. **Runs** shows a run as a vertical graph, one row per level, with **Stop run** at the top. Nodes, Compare analyses and Derby dashboards open full screen with transcripts, outputs, briefs and a follow-up composer. **Launch**, **Planner** and **Fleet** work there as well; a Crew opens on its Team Chat with Chat / Team / Files tabs. Editing the canvas is still a desktop job.

To reach the console from a phone, see [Remote access](remote-access.md).
