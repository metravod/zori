# Runtime CLI reference

`zori` is both the launcher and a control client. Operators use it to start the
console, inspect and steer runs, and manage the machine. Agents running inside a
node use the same binary to see their team and act within their scope. Every
inspection command accepts `--json`.

## Command map

| group | commands | details |
|---|---|---|
| Run | `zori run <flow>`, `zori ui [flow]`, `zori derby --runs …` | [Flow files](flows.md), [Console](console.md), [Compare and Derby](compare-and-derby.md#judge-whole-runs-with-zori-derby) |
| Inventory | `zori harnesses`, `zori models [harness]`, `zori catalog`, `zori skills`, `zori fleet` | [Harnesses](harnesses.md), [Skills](skills.md) |
| Runs and nodes (operator) | `zori runs …`, `zori node …`, `zori wait` | [below](#operator-commands) |
| Orchestration approvals (operator) | `zori runs actions\|approve\|reject` | [Orchestration](orchestration.md#operator-approval-commands) |
| Crew | `zori crew …` | [Crew](crew.md#talking-to-the-team) |
| Agent context | `zori whoami`, `zori team`, `zori context`, `zori output`, `zori message`, `zori messages` | [below](#agent-commands--scoped-tokens) |
| Agent orchestration | `zori spawn`, `zori verdict`, `zori feedback` | [Orchestration](orchestration.md#orchestration-cli-reference) |
| Machine | `zori auth …`, `zori update`, `zori gc` | [Remote access](remote-access.md), [Runs on disk](runs.md#retention-and-garbage-collection) |

`zori <command> --help` prints the exact flags of the installed version.

## Operator commands

`zori ui` writes `<runs_root>/.zori-control.json` (mode `0600`, cleaned up on graceful shutdown) so CLI commands discover the running console automatically. You can also point at a specific server with `--endpoint` / `ZORI_ENDPOINT` and `--token` / `ZORI_TOKEN` (or `ZORI_AUTH_TOKEN`). Read-only commands fall back to `<runs_root>/<id>/state.json` (or `manifest.json`) when no console answers — the server is unreachable or it does not manage the run (404). Any other answer from a live console is authoritative: a server-side storage error is reported as the command's error rather than masked by a disk reread. Offline `node output`, `node logs` and transcript inspection read the node's activity journal, and a missing or corrupt journal fails the command instead of printing an empty result.

```bash
zori runs [--json]                          # list live or on-disk runs
zori runs show <run_id> [--json]            # run summary and node table
zori runs watch <run_id> [--json]           # stream live transitions over SSE
zori runs stop <run_id> [--json]            # stop a live run
zori wait <run_id> [node] [--timeout S]     # block via SSE until settled

zori node list <run_id> [--json]
zori node inspect <run_id> <node> [--json]
zori node output <run_id> <node> [--json]
zori node logs <run_id> <node> [--stderr] [--json]
zori node stop <run_id> <node> [--json]
zori node steer <run_id> <node> "follow-up" [--json]
zori node rerun <run_id> <node> [--json]
zori node answer <run_id> <node> "answer" [--question-id N] [--json]
zori node add <run_id> --husky reviewer --after impl --prompt "Review changes" [--json]

zori runs actions <run_id> [--json]          # pending/resolved orchestration and failover decisions
zori runs approve <run_id> act-N [--candidate harness/model] [--json]
zori runs approve <run_id> act-N --resolution retry_same_pair [--json]
zori runs reject <run_id> act-N [--reason "…"] [--json]
```

For a failover action, omitting `--candidate` approves the first candidate in
the action. `retry_same_pair` is available only when the failure class makes
that useful (notably after a provider quota reset) and does not consume the
node's cross-pair `max_handoffs` budget. Plain `zori runs approve` / `reject`
remain the operator approval commands for spawn, batch, feedback and review
escalation actions.

```bash
zori derby --runs r1,r2[,r3…]                # judge whole pipeline runs blind
  [--harness H] [--model M]                  # optional: a `derby` husky preset may supply them
  [--check "cmd"] [--check-repeats N]        # optional objective check in each run's terminal worktree
  [--in "brief / rubric overrides"]          # judge brief; default rubric otherwise
  [--label run_id=condition …]               # optional trial-group labels
  [--name experiment]                        # flow name run-derby:<name>
```

`zori derby` creates an ordinary pipeline run with a single `view: derby`
judge node — no interactive prompt, so it fits scripts and cron. See
[Compare and Derby](compare-and-derby.md#judge-whole-runs-with-zori-derby)
for the evidence model and rubric.

## Agent commands & scoped tokens

Spawned nodes always receive `ZORI_RUN_ID` and `ZORI_NODE_ID`. Under `zori ui`, each live attempt also receives `ZORI_ENDPOINT` and an ephemeral per-node scoped Bearer token (`ZORI_TOKEN`, prefix `zori_node_`) that is revoked automatically as soon as the attempt finishes or stops; revocation also closes SSE streams already opened with that token. In `manual` (default) runs, agent tokens are restricted to their own run's read endpoints (`/api/agent/whoami`, `/api/runs/:id`, `/api/runs/:id/flow`, `/api/runs/:id/events`, `/api/runs/:id/actions`, `/api/runs/:id/transcript/:node`, `/api/runs/:id/team-context/:node`), lightweight inter-agent messaging (`/api/runs/:id/messages`), and read-only catalog endpoints (`/api/fleet`, `/api/skills`, `/api/harnesses`, `/api/catalog`). In `assisted` and `autonomous` runs, non-chat/non-Derby nodes additionally receive the narrow `Spawn` (when `depth < max_depth`) and `Feedback` scopes for `/api/runs/:id/spawn` and `/api/runs/:id/verdict`. Raw `/api/runs/:id/patch`, operator action approvals (`/api/runs/:id/actions/:aid/approve|reject`), run/node control endpoints, console-admin endpoints, and other-run endpoints remain strictly operator-only (`403`) for all `zori_node_*` tokens even when console auth is off.

This scope is a credential boundary, not a sandbox: when console authentication is disabled, a local process that simply omits the agent token can still call the unauthenticated operator API by design. Do not treat scoped tokens as protection against a malicious already-local agent without OS/environment isolation and an appropriate permission mode.

```bash
zori whoami [--json]        # current node identity, workspace, deps, live token claims
zori team [--json]          # all nodes in the current run and their live statuses
zori context [--json]       # live "# Zori team context" snapshot
zori output <node> [--json] # read a colleague node's output in the current run
zori fleet [--json]         # configured Fleet models and available Huskies
zori message <node> "<text>" [--json] # leave a lightweight message for a colleague (no steer/restart/stale)
zori messages [--unread] [--all] [--mark-read] [--json] # read messages in the current run
```

Unread messages addressed to a node are also injected into its `# Zori team context` under `## Unread messages` on start or continuation.

## Situational Team Context & `zori-team` skill

Set `team_context: true` on a flow or task — or attach the built-in `zori-team` skill (`skills: [zori-team]`), or enable non-manual `orchestration` — to inject a live `# Zori team context` section (goal, orchestration limits, identity including `spawned_by`/`reviews`/`continues`/`iteration`, colleagues with `upstream`/`peer`/`downstream` relations and live statuses, responsibilities, and available CLI commands) into each node's starting prompt. Set `team_context: false` on a task to opt out. Blind Derby judges and raw `prompt` nodes never receive colleague metadata.

## Console HTTP API

The server is the single authority on validity: a boot, save or live edit the
runner would reject comes back as an error. The endpoints are thin, grouped
as: flow authoring (`/api/flows[/open|/validate|/save|/boot]`,
`/api/harnesses[/:id/models]`), runs and steering (`/api/runs[/:id/{events,
transcript/:node,steer,answer,rerun,update-node,rerun-stale,patch,flow,
run-proposal,place-proposal,reject-proposal}]`), planner chat
(`POST /api/chats`), and the planner's inventories (`/api/catalog`,
`/api/skills`, `/api/fleet` — each documented under its own heading below).
`POST /api/runs/:id/patch` takes
`{add: [Task], wire: [[from, to]], unwire: [[from, to]], remove: [id],
pos: {id: {x, y}}}` and applies it atomically.

Node repair has two explicit shapes. `POST /api/runs/:id/rerun` accepts
`{node, task?, mode?}`: the default `restart` is the historical fresh rerun;
`mode: "continue"` keeps the node's existing workspace and starts the chosen
harness/model in a fresh session with a handoff brief containing the previous
output, diagnostics, recent transcript, and attempt-artifact paths. Use
`continue` when switching harness/model for a repair — CLI sessions are not
portable across harnesses — and use `restart` when the workspace itself should
be rebuilt. Because continuation cannot relocate live partial work, changing
`cwd` or `workspace` in the same request is rejected; restart is the correct
mode for those corrections. A terminal node with a resumable session can
still be steered in the same session through `steer` (including after
`failed` or `stopped`).
`POST /api/runs/:id/update-node` accepts `{node, task}` and atomically edits a
node while it is still `pending` or `skipped`; ids and review/spawn relations
are immutable, while harness/model, prompt `in`, `out`, cwd, workspace,
timeout, args/env, permission mode, watchdog/failover settings, skills and the
optional flag can be corrected before the scheduler resolves the node. For a
`skipped` node `depends_on` may only be narrowed (entries removed in their
original relative order), and prompt/output references must point at the
remaining edges. Both endpoints validate harness/model support and unresolved
`${inputs…}` references, persist the effective flow for restart recovery, and
return the current run snapshot. `POST /api/runs/:id/unblock` accepts
`{node, without: [dep…]}` and records the corresponding `allow_missing`
consumer-side override. The override is written to the run-owned effective
flow before the in-memory node repair is applied; a persistence failure returns
an error without changing the node. Error responses use 404 for an unknown
node/dependency, 400 for an invalid or non-edge `without` entry, and 409 when
the node or dependency state is not repairable.

Failover decisions use the shared actions endpoints. `GET
/api/runs/:id/actions` returns the run's action records (open and resolved); a failover payload is
`{kind:"failover", node, failure, attempts, same_pair_retry, handoffs,
max_handoffs, candidates, ask_timeout_secs}`. `POST
/api/runs/:id/actions/:aid/approve` accepts `{}` (first candidate),
`{candidate:"claude/sonnet"}` (or the structured `{candidate:{harness,model}}`
form), or `{resolution:"retry_same_pair"}`. The response is
`{status:"approved", action, node, state}` and the continuation starts
asynchronously. `POST /api/runs/:id/actions/:aid/reject` accepts `{reason?}`;
it marks the parked node `failed`, resolves the action, and lets the ordinary
dependency cascade resume. Approval validates the current handoff budget
again at commit time and returns 409 if that budget has already been exhausted.
A failover park is not answerable or steerable as an ASK park; resolve the
failover action first.
