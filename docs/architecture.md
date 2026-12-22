# Architecture

A map of the codebase for contributors. It describes how the pieces fit and
where to look. It does not replace the code or the decision records. For the
*why* behind each choice, read [`.omut/decisions.md`](../.omut/decisions.md)
and the ADRs in [`docs/design/`](design/).

## The shape of the system

```
          flow.yml / canvas                     browser (Preact + htm, no build step)
                │                                        ▲  compact SSE + lazy detail
                ▼                                        │
   zori run ──► config ─► dag/planning ─► runner (TrackedRun) ◄── ui (axum server, auth,
                                            │  ExecutionCore        crew/compare/derby/
                                            │                       proposal handlers)
               connectors ◄─────────────────┤                             ▲
   (argv/stdin or ACP JSON-RPC per harness) │                             │
                                            ▼                          control
               watchdog (verdicts) ◄── one attempt ──► artifacts      (scoped agent tokens,
                                            │          (run tree,      .zori-control.json)
                                            ▼          manifest)          ▲
                                  state (RunState, Emitter,               │
                                   activity journals)          cli_runtime (zori runs/node/
                                                               crew/spawn… inside and outside nodes)
```

* **One engine (D13).** `zori run` and `zori ui` drive the same `TrackedRun`
  (`src/runner/run.rs`). The terminal is one more front end; it does not have
  a second scheduler.
* **One turn executor.** `ExecutionCore` (`src/runner/core.rs`) runs a single
  agent turn: workspace preparation (`WorkspaceStrategy`), the prompt, the
  spawn (CLI capture or ACP), supervision, capture and attempt persistence.
  Pipeline nodes and Crew members both use it.
* **Per-node readiness.** The DAG comes from `src/dag.rs` (ported from
  zymi-core, D1), but level barriers are gone (D3/D6 as amended). A node
  starts when its own inputs are done and a `max_parallel` slot is free.
* **Local-first state.** Everything about a run lives in its run directory
  (D7). The server is a cache over that tree and can rebuild from it after a
  restart.

## Source map

| module | responsibility |
|---|---|
| `src/main.rs` | clap CLI: argument parsing and dispatch for every `zori` subcommand. |
| `src/config.rs` | The flow schema (`Flow`, `Task`, `CrewConfig`, `Orchestration`, `Watchdog`, `HarnessOverride`) and its validation. |
| `src/dag.rs` | Dependency planning and cycle detection. |
| `src/connectors.rs` | Built-in harness definitions, personal/flow overrides, argv planning, resume plans, per-harness stream parsers. |
| `src/models.rs`, `src/catalog.rs` | Model discovery per harness and the planner-facing catalog (models, executables, quota). |
| `src/runner.rs` + `src/runner/` | Execution: `run.rs` (`TrackedRun`, scheduling, steer/rerun/continue), `core.rs` (`ExecutionCore`), `planning.rs` (plan, dry run), `prompt.rs` (prompt assembly), `exec.rs`/`capture.rs`/`groups.rs` (processes, capture, process groups), `acp.rs`/`acp_exec.rs` (Agent Client Protocol client), `paths.rs`/`worktree.rs`/`env.rs` (workspaces, Git worktrees, execution env), `graph.rs` (live graph edits), `orchestration.rs` (spawn, verdicts, iterations), `questions.rs`, `derby_check.rs`. |
| `src/watchdog.rs`, `src/watchdog/activity.rs` | Supervision verdicts over a finished attempt (accept, nudge, retry, park a question) and liveness evidence. |
| `src/state.rs` | `RunState`, `TaskNode`, `Emitter` (authoritative state + broadcast), the activity journal, compact browser projections. |
| `src/artifacts.rs` | The single owner of every path in a run directory, the manifest, attempt records and the zori-owned execution env. |
| `src/crew/` | Crew mode: `model.rs` (persistent state), `scheduler.rs` (`CrewCoordinator`: queues, routing, budgets, cycles), `context.rs` (prompts and the `zori-crew` skill), `diff.rs` (non-invasive shared-cwd diffs and commit-aware attribution), `workspace.rs` (member worktrees and the trunk). |
| `src/ui.rs` + `src/ui/` | The `zori ui` server: `router.rs` (routes, embedded web assets), `runs.rs` (boot, load, persist), `control.rs` (run/node control and agent endpoints), `crew.rs`, `compare.rs`, `derby.rs`, `proposal.rs`/`chat.rs` (Planner), `auth.rs`/`guard.rs` (auth middleware, host/origin guard), `settings.rs`, `version.rs` (self-update). |
| `src/control.rs` | Control-plane discovery and per-attempt scoped agent tokens (`AgentScope`). |
| `src/cli_runtime.rs` | The HTTP/offline client behind `zori runs/node/wait/crew/spawn/verdict/whoami/…`. |
| `src/team.rs` | `# Zori team context` and `# Zori crew context` rendering. |
| `src/skills.rs` | The four-layer skill store and the built-in skills (`skills/*.md`, embedded with `include_str!`). |
| `src/fleet.rs`, `src/husky.rs` | `~/.zori/fleet.json`: the model roster and task presets. |
| `src/compare.rs`, `src/derby.rs` | Server-side logic of the compare and derby huskies. |
| `src/proposal.rs` | Planner proposals: parse, validate, repair, hash-checked launch. |
| `src/gc.rs` | Offline, dry-run-first retention (D18). |
| `src/auth.rs` | Password store, session cookies, Bearer tokens, rate limiting. |
| `src/update.rs` | `zori update` self-update with `SHA256SUMS` verification. |
| `web/` | The console. Native ES modules, Preact + htm vendored in `web/vendor/` (D14). `app.js` (shell), `store.js` (state), `canvas.js`/`graph.js` (graph), `panels.js` (tool windows), `node-transcript.js` (dialogue), `crew.js`, `compare.js`, `derby.js`, `phone.js`, `styles.css`. |
| `skills/` | Built-in skill sources (`zori-config`, `zori-planner`, `zori-team`, `zori-subplanner`, `zori-crew`, `zori-compare`, `zori-derby`). |
| `tests/` | Integration tests: `cli.rs` (the binary), `acp.rs` (ACP against fixtures); `tests/fixtures/` holds recorded streams and fake harnesses. |

## Lifecycle of one attempt

1. **Admission.** The scheduler claims a ready node and a `max_parallel` slot.
   Crew does the same per member queue and also takes a per-cwd lock.
2. **Workspace.** `paths.rs`/`worktree.rs` allocate a worktree at the run's
   pinned base and apply upstream `delta.patch` files, or a scratch or in-place
   directory. Crew worktree mode syncs the member checkout from the trunk.
   `artifacts.rs` allocates the attempt's temp and build dirs.
3. **Prompt.** `prompt.rs` renders `in`, dependency sections, skills, `# Output`
   and the protocol preamble. Team or crew context is added when enabled.
4. **Spawn.** `connectors.rs` plans the argv/stdin (or an ACP session).
   `capture.rs`/`acp_exec.rs` stream output into the node state and journal.
   Under `zori ui`, a scoped agent token is issued for the attempt and revoked
   when it ends.
5. **Verdict.** `watchdog.rs` decides: accept, nudge the same session, retry
   from scratch, or park a question.
6. **Capture and persist.** Git changes become `changes.patch`/`delta.patch`
   (Pipeline) or `changes.diff` (Crew). The attempt record goes to the manifest,
   and an accepted result is published to `zori/<run-id>/<task>`. Crew worktree
   mode commits the member branch and integrates it into the trunk before any
   reply is delivered.

## Run state and the activity journal

The browser never receives full state on every change: `/ui-events` streams a
compact projection, and node details are fetched lazily. On disk, `state.json`
stays bounded and heavy payloads live in per-node `activity.jsonl` journals.
The contract below is what recovery and lazy reads rely on. Change it only
together with its tests in `src/state.rs`.

`state.json` is intentionally bounded. Transcript turns, ACP thoughts and
tool-call payloads, final output and stderr are appended incrementally to the
node's `activity.jsonl`; the state file keeps counts, byte lengths, small
previews, versions, the journal path and the committed journal byte boundary
needed for rendering and recovery. Older runs with those fields inline in
`state.json` remain readable with the same logical content: zori writes a
repair snapshot into the journal on first load and only then compacts the
state file. If the journal cannot be written, the inline representation
remains the correctness fallback. Terminal nodes reload as metadata only; the
console/API hydrates one node's journal when its detail, legacy full state,
downstream prompt evidence or a transcript-chat session digest is actually
needed. `activity.jsonl` is append-only run evidence (it is not a retention
or garbage-collection mechanism). Each line is a versioned JSON object with
an `op`. Current journals frame one mutation as `batch-start`, the detail
events (`turn`, `turn-append`, `tool`, `tool-output-append`, `output-set`,
`output-append`, `stderr-set`, clear operations, or `reset` plus a complete
repair snapshot) and `batch-end`; the byte boundary published in `state.json`
is part of that commit contract. A torn or otherwise incomplete batch is
discarded atomically rather than replayed as a prefix, and a later `reset`
snapshot starts a clean generation. A file shorter than its published
committed boundary is a hard hydration/validation error, not a valid stale
prefix. The first dependent mutation that cannot prove the committed
boundary from zori's own in-memory append/verification cursor replays that
boundary and compares the complete detail payload; truncation, corruption or
semantic divergence forces a full `reset` repair instead. Steady-state
streaming then uses that incremental cursor (byte boundary, file fingerprint
and bounded head/middle/tail samples) rather than rereading the whole journal
for every chunk, so hot append paths stay linear in the new events instead of
quadratic in the stream. A changed fingerprint falls back to full replay. The
cursor is a non-adversarial integrity cache, not a substitute for reader-side
validation: replaying consumers still diagnose framing/corruption from the
journal itself. Legacy v1 journals
without batch frames remain readable; their next mutation is written as a
framed repair snapshot. Execution inputs, continuation handoffs, analytical
compare/derby evidence and transcript detail hydrate required journals
strictly: a missing or corrupt journal fails the admission/request path
rather than becoming an empty authoritative input. Journal
writes also maintain an append-side `activity.index` performance hint. Lazy
browser detail replay uses it to read batch frames and only the requested
channels, skipping excluded raw thought/tool payload bytes without decoding
or retaining them; index mismatch/corruption falls back to the sequential
journal reader, which itself routes channels from the small canonical `op`
prefix and streams excluded events past in bounded chunks. Legacy full-state
mutation acknowledgements still hydrate and return the old payload-bearing
`RunState` shape; if that hydration fails, the acknowledgement is a storage
error rather than a false empty-payload projection. `GET /api/runs/:id` and
the legacy `/events` stream use the same strict rule: the initial response is
a storage error, or the stream closes with a server-side warning, instead of
emitting a real node as an empty payload.

## Extension points

* **A new built-in harness.** Add a `Connector` arm and its id to
  `builtin_ids()` and `ENV_BIN` in `src/connectors.rs`. Add its stream parser
  and resume plan, model discovery in `src/models.rs`, and permission-mode
  mapping. Record real CLI output under `tests/fixtures/` and test the parser
  against it. Document it in [Harnesses](harnesses.md). Users can add a CLI
  without code through `~/.zori/harnesses.yml`.
* **A built-in skill.** Add `skills/<name>.md`, then an `include_str!` const,
  a resolver arm and the name in `BUILTINS` in `src/skills.rs`.
* **A console module.** Add the file under `web/` and register it in
  `WEB_FILES` in `src/ui/router.rs`. Assets are embedded in the binary, and an
  unregistered file 404s in a release build even if it works with
  `ZORI_WEB_DIR`.
* **An HTTP endpoint.** Add the route in `src/ui/router.rs` and the handler in
  the matching `src/ui/*.rs`. If agents may call it, extend
  `agent_route_allowed` and the scopes in `src/control.rs`. Operator-only
  mutations must stay `403` for `zori_node_*` tokens.
* **A flow field.** Add it to `src/config.rs` with
  `#[serde(default, skip_serializing_if = …)]` so old files load and saved
  YAML stays clean. Validate it in `plan()` or the console spec validator
  (`src/ui/spec.rs`). Document it in [Flow files](flows.md) and in the built-in
  `zori-config` skill.

## Design records

| record | topic |
|---|---|
| [`.omut/decisions.md`](../.omut/decisions.md) | D1–D19: the short-form decision log (engine, worktrees, permissions, stores, retention, Crew isolation, …). |
| [`docs/design/crew.md`](design/crew.md) | ADR: Zori Crew (standing teams), the scheduler, contracts, UI (in Russian). |
| [`docs/design/crew-worktrees.md`](design/crew-worktrees.md) | ADR: per-member Crew worktrees, trunk integration and land (D19, in Russian). |
| [`docs/design/ask-dialogue.md`](design/ask-dialogue.md) | UI spec for the ASK question card and reply composer. |
