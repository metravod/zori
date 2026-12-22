# Using Zori

## Run artifacts

Every run — `zori run` and `zori ui` alike — writes a tree under the
runs root (`zori-runs/`, override: `ZORI_RUNS_ROOT` for `run`, `--runs-root`
for `ui`):

```
zori-runs/<flow>-<unix-millis>/
  manifest.json                provenance index: inputs, levels, per-attempt
                               status/timings/checksums (atomic rewrites)
  state.json                   bounded ui/recovery state: scheduling metadata
                               plus per-node detail journal references (zori ui runs)
  sessions/                    coddy session storage for this run
  worktrees/<task>/             retained Git checkout for the task
  zori-owned/README.md           execution-environment ownership/layout contract
  zori-owned/tmp/<task>/<attempt>/
                                 attempt-local TMPDIR (no reuse across retries)
  zori-owned/build/<task>/cargo-target/
                                 task-shared Rust target cache across retries/steers
  zori-owned/inventory/<task>/<attempt>.json
                                 schema-1 inventory of zori-owned env paths
  tasks/<task>/work/             isolated scratch directory
  tasks/<task>/                 worktree.json, branch, base, result.json, result.patch
  tasks/<task>/activity.jsonl   append-only transcript/output/stderr detail journal
  tasks/<task>/activity.index   best-effort byte-offset channel index for lazy reads
  tasks/<task>/<attempt>/       r0 = first run, later IDs = follow-up attempts
    prompt.txt  out.txt  err.txt  meta.json  diffstat.json  changes.patch
```

* The fully rendered prompt is kept per attempt — the provenance a re-run or
  a future `fork` replays. `meta.json` records the exact argv, env var *names*,
  child exit, supervision verdict, timings, checksums and zori executable
  identity. `state.json` gives the live task state and its terminal time.
  An attempt can finish with a question or a retry verdict while the task
  remains active.
* Prompts can name paths: `${run.dir}`, `${project.dir}` (the flow `cwd`, or
  zori's own), `${task.dir}`, `${task.work}`, and `${steps.<id>.dir}` — the
  upstream task's artifact subtree. Use `${steps.a.dir}/work/note.txt` for an
  upstream scratch file. Children also get `ZORI_RUN_DIR`,
  `ZORI_TASK_DIR`, `ZORI_TASK_WORK`, `ZORI_PROJECT_DIR` plus the execution
  environment variables described below.
* Run ids are millisecond stamps, monotonic in-process — back-to-back boots
  never share a directory.
* `state.json` is intentionally bounded. Transcript turns, ACP thoughts and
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

### Zori-owned execution environment

Harness processes inherit zori's normal process environment, minus zori's
control/auth credentials and plus connector/task `env` pairs. Zori also
installs controlled defaults before those configured pairs (so an explicit
connector/task value still wins per key):

| variable | default | lifetime / tradeoff |
|---|---|---|
| `ZORI_OWNED_DIR` | `<run>/zori-owned` | root of disposable zori-owned execution state |
| `TMPDIR`, `ZORI_TMPDIR` | `<run>/zori-owned/tmp/<task>/<attempt>` | fresh for every execution attempt (`r0`, `r1`, steer nonce); prevents a failed attempt's mutable temp files from contaminating the retry |
| `TEMP`, `TMP` (Windows only) | same attempt-local directory | Windows toolchains generally do not honor POSIX `TMPDIR`; both conventional variables stay inside the same zori-owned boundary |
| `ZORI_BUILD_DIR` | `<run>/zori-owned/build/<task>` | shared by the task's retries/steers for incremental build reuse |
| `CARGO_TARGET_DIR` | `<run>/zori-owned/build/<task>/cargo-target` | shared by the task's attempts, avoiding a cold Rust build on every retry without sharing target state between independent tasks |

`CARGO_HOME` is deliberately not redirected: registry/dependency caches keep
their normal user-level reuse, while compile output no longer lands in the
checkout's `target/` or in ambient `/tmp`. This is the explicit isolation
tradeoff: temp state is attempt-local, Rust compile artifacts are task-local
and reusable, and independent tasks do not contend over one target dir. A
flow that deliberately wants another location can set `TMPDIR` or
`CARGO_TARGET_DIR` in connector/task `env`; the value is then outside the
zori-owned retention boundary by the operator's choice. Only variable names
are recorded in `meta.json`, never values.

`zori-owned/inventory/<task>/<attempt>.json` is the schema-1 inventory record
for these allocations. Its `paths` object is relative to the run directory
and authoritative; `absolute_paths_at_creation` is diagnostic only because a
run tree can move. `env_defaults` names the variables for which zori-owned
defaults were allocated; a deliberate connector/task override does not rewrite
the inventory or bring the external location into that boundary. Machine-readable
`ownership`, `disposable`, `user_source_allowed` and `retention` fields
distinguish attempt temp state (`scope: "attempt"`, never reused) from
reused task build caches (`scope: "task"`), with lifecycle hints such as
`attempt-terminal` and `task-inactive`. `zori gc` uses those records as the
only authorization for cache cleanup; it does not infer cache ownership by
scanning arbitrary user worktrees. This layout is an
ownership and inventory contract, **not an OS sandbox**: zori refuses
pre-existing symlinked components when allocating these directories, but agent
processes still run with their normal filesystem permissions.

One deliberate compatibility limit remains: because the controlled temp root
lives below the run directory, a long runs-root/run-id/task path can exceed
the small `AF_UNIX` `sun_path` limit (108 bytes on Linux, 104 on macOS) when a
tool creates a Unix socket directly inside `$TMPDIR`, even though ordinary
file creation still works. Zori does not silently fall back to ambient `/tmp`:
for a tool that needs Unix sockets in its temp directory, set a deliberately
short `TMPDIR` in connector/task `env` and treat that location as
operator-managed outside zori's retention boundary. On Windows, zori sets
`TEMP` and `TMP` as well as `TMPDIR` because many native tools ignore the
POSIX variable.

### Workspace modes

| `workspace` | Where the task runs |
|---|---|
| Omitted (automatic) | In a Git checkout, each task gets its own worktree. Outside Git, each task gets its own scratch directory. If worktree setup fails, Zori uses scratch and records the cause in stderr and `metrics.workspace_fallback`. |
| `worktree` | Requires Git and fails the task if checkout setup fails. |
| `task` | Uses `tasks/<task>/work`, with the existing explicit `cwd` override. |
| `flow` | Runs in place in the task's explicit `cwd`, the flow's `cwd`, or Zori's own directory. |

For a worktree, Zori finds the repository from the task's `cwd`, the flow's
`cwd`, or Zori's own directory, in that order. An in-repo subdirectory maps
to the corresponding directory in the worktree. `${task.work}` and
`ZORI_TASK_WORK` point at the worktree root. Existing flows with
`workspace: task` or `workspace: flow` keep their cwd rules.

**Commit the shared starting point before running Derby.** Zori pins each
repository's HEAD in `manifest.json` at admission. The worktrees start at that
commit even if HEAD moves during the run. Local uncommitted files stay in the
original checkout. For a regular task, Zori applies completed upstream patches
in transitive topological post-order, using each ancestor's incremental
`delta.patch` exactly once so diamond-shaped DAGs do not collide on inherited
edits. Runs created before `delta.patch` fall back to cumulative `result.patch`;
such a legacy patch is skipped only when the whole patch is already present,
so partially overlapping legacy diamonds can still conflict. A required
dependency's conflict fails the node with `patch-conflict`. An optional
dependency's conflict is reported in the brief and the rest of its inputs still
apply. Derby and Compare read the separate results of their dependencies. A
fresh retry recreates the task's starting tree and reapplies its inputs. If an
interrupted attempt left uncaptured edits, Zori saves them under the new
attempt's `before-reset/` directory before resetting. Steer resumes in the same
worktree.

Each worktree attempt records a binary-capable `changes.patch` relative to
the pinned base, an incremental `delta.patch` relative to the post-dependency
tree, and `diffstat.json` with counts and post-image hunk ranges. Capture
includes tracked/index changes and — subject to the generated-artifact
boundary below — working-tree untracked files that Git does not ignore. The
accepted cumulative result is saved as `result.patch` and
`result.json`. Zori records it on the `zori/<run-id>/<task>` branch, whose
name is saved in the task's artifact directory. Apply `result.patch` from the
original repository with `git apply /path/to/result.patch`, merge the result
branch, or restore selected paths from it with
`git checkout <branch> -- <path>`.

Capture has an explicit generated-artifact boundary. Before zori performs its
own implicit intent-to-add for capture, it skips working-tree-only files below
these directory components at any depth: `target`, `node_modules`, `.venv`,
`venv`, `__pycache__`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox`,
`.next`, `.nuxt`, `.turbo`, `.parcel-cache`, `.gradle`, `DerivedData`, `Pods`,
`coverage` and `zori-owned`. The rules match exact components only: a file or
directory such as `src/targets` is unaffected, and a plain file named
`target` is not excluded merely because of its name. Ambiguous names such as
`build`, `dist` and `out` are
**not** excluded merely by name because they often contain meaningful source.
When generated files are skipped, `diffstat.json` carries
`capture_exclusions` with a count of collapsed skipped paths (a wholly
untracked generated directory counts once rather than once per file inside),
up to 32 example paths and the rules that matched. They are therefore visible
rather than silently dropped, without making capture memory proportional to a
large generated tree.

The filter never rewrites tracked content or the user's index. Changes to a
file already tracked by Git are captured even inside one of those directories,
because tracking it is stronger evidence of intent than the directory name.
Likewise an agent/operator can deliberately capture an otherwise untracked or
ignored file by staging it (`git add`, or `git add -f` where an ignore rule
applies) before the process exits. Without that explicit intent, Git-ignored
untracked files remain outside patches: ignore rules often protect secrets and
machine-local state, so zori does not bulk-force them into transferable patch
artifacts. Meaningful unignored source files outside the narrow generated
rules, including binary files, remain part of `changes.patch`/`delta.patch` as
before.

Worktrees, branches and attempts are retained until the operator explicitly
reclaims them with [`zori gc`](#retention-and-garbage-collection). The command
unregisters validated zori worktrees, deletes exact `zori/<run-id>/<task>`
branches and removes terminal run directories as one audited operation. An
external runs root keeps run artifacts outside the project checkout.

The run state API exposes `nodes[<id>].metrics` with elapsed wall seconds,
attempts, nudges, retries, ASK count, timeouts, the latest verdict, token usage
and USD cost where reported. Token and cost totals use the available CLI
events. Unreported values are JSON `null`, displayed as “n/a”.

## Steer it live: `zori ui`

Open the DAG in a live console at
`http://127.0.0.1:8787`:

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

### Console authentication and remote access

Because the console can launch local CLI agents, keep it on `127.0.0.1` without
auth, or enable built-in authentication and terminate HTTPS in front of it:

```bash
# 1. Store an Argon2id password hash + session signing key in ~/.zori/auth.json (0600)
zori auth set-password

# 2. Start the console on loopback, allowing your HTTPS public origin
zori ui --public-url https://zori.example.com --trust-proxy
```

Once auth is configured (in `~/.zori/auth.json` or via env), **every** `/api/*`
endpoint — including SSE streams (`/api/runs/:id/events`) and loopback calls
from a local reverse proxy — requires either a signed `HttpOnly; SameSite=Lax`
session cookie (valid 30 days, survives restarts and one-click updates; explicit
logout revocations are persisted as per-session files in `~/.zori/auth-revoked.d/`) or an
`Authorization: Bearer <token>` header. Login attempts are charged up front
before Argon2id verification runs, bounded by concurrency and progressive
per-IP + global rate limiting. `ZORI_AUTH_*` secret env vars are scrubbed from
all spawned agents, `check:` commands and helper CLIs.

Serving authenticated credentials over plain HTTP on a non-loopback `--bind` or
non-loopback `http://` `--public-url` is refused by default; keep `--bind` on
`127.0.0.1` behind HTTPS, or pass `--allow-insecure-http`
(`ZORI_ALLOW_INSECURE_HTTP=1`) when the link itself is encrypted (e.g.
Tailscale/WireGuard). `--trust-proxy` reads only the right-most
`X-Forwarded-For` address appended by your reverse proxy (ignoring client-set
`CF-Connecting-IP` / `X-Real-IP`).

**Auth CLI & environment overrides:**

```bash
zori auth set-password [--password-stdin]   # set/change password & revoke browser sessions
zori auth status                            # show active auth state (never prints secrets)
zori auth revoke                            # rotate session key (sign out all browsers)
zori auth disable                           # remove ~/.zori/auth.json
zori auth token create <name>               # generate a Bearer token (printed once)
zori auth token list                        # list token ids, names, timestamps
zori auth token revoke <id-or-name>         # revoke a Bearer token
```

For headless or systemd deployments, environment variables override the file:
`ZORI_AUTH_PASSWORD_HASH` (Argon2id PHC string), `ZORI_AUTH_PASSWORD`,
`ZORI_AUTH_TOKEN`, `ZORI_AUTH_SESSION_SECRET`, `ZORI_PUBLIC_URL`
(comma-separated), and `ZORI_TRUST_PROXY=1`.

**HTTPS reverse proxy / tunnel recipes:**

- **Caddy** (VPS + domain — automatic Let's Encrypt HTTPS, SSE streaming works out of the box):
  ```caddyfile
  zori.example.com {
      reverse_proxy 127.0.0.1:8787 {
          flush_interval -1
      }
  }
  ```
- **Cloudflare Tunnel** (home server / behind NAT — no open ports, instant HTTPS):
  ```bash
  # Point your tunnel hostname (e.g. zori.example.com) to http://127.0.0.1:8787
  cloudflared tunnel run <tunnel-name>
  zori ui --public-url https://zori.example.com --trust-proxy
  ```
- **nginx** (disable buffering so live SSE snapshots stream immediately):
  ```nginx
  location / {
      proxy_pass http://127.0.0.1:8787;
      proxy_http_version 1.1;
      proxy_set_header Host $host;
      proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
      proxy_set_header X-Forwarded-Proto $scheme;
      proxy_buffering off;
      proxy_cache off;
      proxy_read_timeout 3600s;
  }
  ```

The console is laid out like an IDE: the graph canvas sits in the middle and
tool-window buttons on the edges open panels (click again to close, drag a
panel's edge to resize, **⌥1–⌥9** toggle them). The top bar shows the current
**project folder** — the default working directory for new nodes and planner
chats. Click it to change the folder at any time; the setting persists across
restarts.

Next to the logo the console shows its own version. When GitHub has a newer
release, the version lights up as a link with an **⌃**: click it and the
console downloads the release, checks it against `SHA256SUMS`, swaps the
binary and restarts on it in place — the page reloads when it is back, on the
same address. Agents still running stop as on a Ctrl-C restart and keep their
sessions; a confirm step appears first when something is running or drafted on
the canvas. Homebrew installs link to the release instead (`brew upgrade
metravod/tap/zori`). `GET /api/version` and `POST /api/update` are the same
two steps for scripts.

| strip | windows |
|---|---|
| left, top | **Runs** (history, `+` = new canvas) · **Pipelines** (saved flows) · **Fleet** (**Harness** and **Huskies** tabs) · **Artifacts** |
| left, bottom | **Timeline** (attempts per node, watchdog marks) · **Logs** (status changes of this session) |
| right | **Node** (transcript, brief, output, chat with that agent) · **Planner** (chat with the supermodel) · **Inbox** (questions, failures, stale nodes, spawn/iteration approvals) |

Each card is one task: its status colours the whole border, and it shows the
time spent, transcript turns, output size, watchdog interventions and the
agent's current output line. Coddy print-mode keeps its pipes quiet until the
final answer, so while it works the card reads its session store instead: the
live line names the newest tool call (`edit web/panels.js`) and the size grows
with the transcript. **⌘K** opens a command palette (commands, nodes,
runs, "add node: harness · model").

**Building on the canvas.** Drag a harness·model from **Fleet** onto the
canvas: the chip turns into a card outline and drops in as a *draft* node.
Dropped just right of another card, it wires itself to that card. Pull a
card's **●** output onto another card to wire them; releasing on empty space
opens a picker for a new node there, and so does a double-click. An edge
carries data by itself — the consumer's prompt gets each input's result under
`# <id>`; `${steps.<id>.output}` in a brief places it explicitly instead.
Write each draft's brief in the Node panel, then **▶ Run**. Shift-click
selects several cards, ⌫ deletes, ⌘Z undoes local edits, **F** fits the view.

**Editing a live run** works the same way (D12): drop a new node into a running
or finished run and **Run N new** adds it — it starts as soon as its inputs are
done and an execution slot is available. The run's `max_parallel` applies
to regular, manual and newly added tasks. Omit it to allow all ready tasks.
Wire, unwire or delete nodes that are not working; a finished node whose inputs
change goes stale. New nodes inherit the current project folder as their
working directory; change it per-node in the **Brief** tab. The edited graph is
saved as `<run dir>/flow.yml`, so a restart reloads it, and saved pipelines
are never rewritten.

After a turn finishes, send a follow-up in the Node panel to resume the same
Coddy, Codex, OpenCode, Claude Code, pi or Qwen Code session. A changed output
marks downstream tasks stale; **Rerun stale** refreshes them. A failed node offers **Rerun** on the
same or another fleet model, and the **Brief** tab reruns it with an edited
prompt or model. A node made from the built-in **compare** husky reads the
outputs wired into it and maps which ideas all, some or only one agent had;
**Open analysis** in its chat (or on its card) shows the grouped ideas, each
anchored to a verbatim quote highlighted in the source's output, with the old
time/turns/attempts metrics in the header. Select any text and **Ask** steers
the compare agent's own session. See [Huskies](#huskies).

The console persists run state on disk and reloads it after a restart; open any
earlier run from **Runs**. For front-end work, `ZORI_WEB_DIR=web zori ui` serves
the console's ES modules from disk instead of the copy embedded in the binary.

### Judge implementations with Derby

Commit the shared starting point. Wire a brief to each coding arm, add the
**derby** husky from the Fleet, pick its judge model, and wire the arms into
it. In the judge's **Brief**, set **Objective check** to the project's test
command. For example, a YAML judge for three existing nodes looks like this:

```yaml
- id: judge
  husky: derby
  harness: codex
  model: gpt-6.2-sol
  depends_on: [plain, skilled, alternate]
  check: python3 -m unittest -v
  in: |
    Judge how well the implementations solve the brief.
    criterion: Covers empty input and boundary values
```

The server runs the same shell command in each dependency's worktree with a
600-second timeout (override with `ZORI_DERBY_CHECK_SECS`). A failed check
appears on the arm's card. The judge receives lettered reports, patches,
measured metrics and check results. Keep identifying details out of the
arms' own reports when you want a blind comparison.

The defaults score task completion, collateral changes, code quality and
report accuracy from 0 to 2. Use a line such as
`replace code-quality: Follows the repository's streaming API` to override a
criterion. An optional suffix such as `; 0=missing; 1=partial; 2=complete`
defines the three labels.

**Open derby** shows the arm identities and the judge's conclusions. Use
**Code** for patches, **Approaches** and **Scores** to inspect the cited
evidence, and **Timeline** to open an arm's transcript. **Text compare**
opens the same reports in the text analysis window. **Apply** shows each
retained branch and a patch download. The API serves the report at
`GET /api/runs/:id/derby/:node` and the text comparison at `?as=compare`.

### The watchdog: nudges, retries, and questions to you

One engine drives both front ends: the console and `zori run` supervise
first runs, reruns and their automatic follow-ups the same way. A manual
chat steer runs once. In the terminal, a blocking question prints `ASK:`
and waits for your answer on stdin; with stdin redirected (or at EOF) the
run continues unattended and auto-answers.

- At an agent's deadline zori checks the last ten minutes for fresh
  stdout bytes (including a partial line) or a new transcript write from the
  current Coddy session. With evidence of activity, the same attempt gets ten
  more minutes and the node transcript records the reason. Each extension
  requires fresh evidence. Silence, stderr diagnostics and Zori heartbeats
  alone leave the deadline in force. Set `watchdog: {extend_on_progress: false}`
  on the flow or a task for a hard timeout.
- **An unfinished reply** (the `<response clipped` marker, empty assistant text,
  or an entire reply consisting of placeholders such as "Continuing…") is **nudged**: the *same* session is resumed with a message that
  orders the model to stop working and produce the final answer now — a naive
  "continue" would feed the very loop that killed the node.
  If the last nudge also yields an unfinished reply, the node fails.
- **Coddy's step limit** applies to one turn. Coddy can exit successfully
  with a progress report on stdout and an `agent.max_turns` notice on stderr.
  With a nudge available, Zori asks the same session once for the requested
  result using its existing history. The prompt asks Coddy to report completed
  work and checks, and to flag outstanding work with `ZORI_INCOMPLETE`.
  An unfinished or failed summary leaves the node failed and its transcript
  available for manual continuation. With no nudges left, the original
  partial report is retained as a failed attempt.
- **OpenCode can finish a report after a tool requested interactive input.**
  If its final step closes with `stop` and OpenCode subsequently reports the
  cancelled input request, the watchdog checks the final step's text. A usable
  reply goes downstream immediately. The attempt retains the original exit
  code, diagnostic and raw stream, and the node chat records the decision.
- **A failed attempt** (timeout, non-zero exit, a Codex, OpenCode, Claude Code, pi, Qwen Code or Antigravity stream error,
  an interrupted model turn, or a standalone diagnostic such as `connection lost` or
  `usage limit exceeded`) is **retried from
  scratch** — a fresh session, a fresh attempt dir (`r1`, `r2`, …).
  Deterministic driver errors (a broken prompt, a missing binary) are not
  retried. The manifest records the reason alongside the actual exit code.
  Failed Codex, OpenCode, Claude Code, pi, Qwen Code and Antigravity attempts retain the
  captured event stream in `stdout.log`.
- **Blocking questions** use a standalone `ASK: Which branch?` line. The agent
  ends its turn and the node waits for the operator: in the console through
  the node chat or the run's **Questions** menu, in `zori run` through a
  terminal prompt.
- **Inline questions** use `ASK_INLINE:`. The console displays them as soon as
  the CLI emits the assistant message. The agent can finish independent work
  during this turn. Either prefix accepts plain text or a single-line payload
  such as `ASK_INLINE: {"question":"Report format?","options":["CSV","JSON"]}`.
  Choose an option or enter a free-text answer in the node chat or the attached
  run's **Questions** menu. The tab title flags pending questions.
- At the end of the turn, the node waits for **all** outstanding answers.
  Replies can arrive in any order. Zori passes them together on the next turn
  of the same session. The node releases its execution slot while parked.
  Its dependents wait for its result while independent branches continue.
  `ask_timeout_secs` starts at this boundary and defaults to unlimited.
  Reloading the page restores the attached run and its pending questions.
  Restarting the server leaves interrupted nodes stale, with their saved
  questions and answers visible in the chat history.
- **Unattended mode** (overnight): `watchdog: {unattended: true}` swaps the
  preamble for "nobody will answer — assume and proceed", and a question
  that slips through anyway is auto-answered with exactly that, capped at
  two canned answers per node.

Every automated action is recorded honestly: a `zori` **system turn** in the
transcript (never masquerading as you), one artifact dir per attempt
(`r0`, `r1`, `t<secs>` for every resume — nudge, answer or steer alike), and
the manifest indexes them all. The knob block, flow-wide with per-task
overrides on any field:

```yaml
watchdog:
  unattended: true      # "don't ask" preamble + canned auto-answers
  ask: true             # teach the ASK: protocol (default)
  nudges: 1             # auto-continues for unfinished replies (default 1)
  extend_on_progress: true # extend an active attempt at its deadline
  retry: 1              # from-scratch retries for failed attempts (default 1)
  ask_timeout_secs: 0   # how long a parked question waits (0 = forever)
tasks:
  - id: fixes
    watchdog: {nudges: 3, retry: 0}   # per-task override, rest inherited
```

Absent block = the defaults shown (the supervisor is on; `ask: false` +
`nudges: 0` + `retry: 0` switches it off). Coddy, Codex, OpenCode, Claude Code, pi, Qwen Code and Antigravity receive the question
protocol by default.
Text CLIs can opt in with `transcript_chat: true` in their harness definition.
The console posts `{node, question_id, text}` to
`/api/runs/:id/answer`. Older clients can omit the ID for a single
unanswered question on a waiting node. Each ID accepts one answer.

### Plan with the supermodel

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
Earlier conversations stay in the Planner's selector.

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
node only while it is still `pending`; ids, dependencies, and review/spawn
relations are immutable, while harness/model, prompt `in`, `out`, cwd,
workspace, timeout, args/env, permission mode, watchdog settings, skills and
the optional flag can be corrected before the scheduler resolves the node.
Both endpoints validate harness/model support and unresolved `${inputs…}`
references, persist the effective flow for restart recovery, and return the
current run snapshot.

## Crew: a standing team with a Team Chat

A Pipeline is a DAG: edges carry data, the run ends, and the graph is done. A
**Crew** is the other shape — a standing team of named members with one **Team
Chat**. Members either share the working directory (`shared`) or work in
persistent per-member Git worktrees (`worktree`). Nothing is wired in advance:
you address members by name (`@architect`, `@qa`), they address each other the
same way, and the team stays on its canvas between requests so you can come
back tomorrow and pick the conversation up.

Create one from the console (**New ▸ New Crew**, then **+ Add member**) or open
a flow file marked `mode: crew`; a Crew is driven from the live console, not
from headless `zori run`.

```yaml
name: backend-squad
mode: crew                      # omitted (or pipeline) keeps every existing flow unchanged
cwd: /srv/dev/my-project       # project checkout; shared cwd or the source of member worktrees
crew:                           # all optional
  max_parallel: 2               # members running at once (Crew default: 2)
  max_autonomous_hops: 12       # ask + handoff + reply budget per conversation chain
  max_ask_depth: 6
  max_queue_per_member: 32
  history_window: 5
  workspace: worktree            # optional; new git Crews default to this, existing/non-git Crews to shared
  integration:
    union_paths: [.omut/log.md]  # union-merge hot append-only files in the Crew trunk
    fix_attempts: 1              # automatic conflict-fix turns before operator escalation
  land:
    target: main                 # branch the integrated Crew trunk lands on
    mode: squash                 # or merge
    members: [release]           # members allowed to run zori crew land
  link_ignored: [.omut/local]    # ignored machine-local paths symlinked into member worktrees
tasks:
  - id: architect
    role: System design and API contracts
    harness: codex
    read_only: true             # shares the cwd lock with other readers, writes no changes.diff
    in: Keep interfaces minimal and composable.   # permanent instructions; optional in Crew
  - id: backend
    role: Rust implementation
    harness: claude
    permission_mode: accept-edits
```

Member ids are lowercase (`^[a-z0-9][a-z0-9_-]{0,39}$`) and become the `@name`.
Pipeline-only fields (`depends_on`, `${steps.*}` references, `reviews`,
`continues`, `view: compare|derby`, non-manual `orchestration`) are rejected in
Crew flows.

### Worktree isolation, integration, and landing

With `crew.workspace: worktree`, members whose task does not override `cwd` or
`workspace` execute in persistent per-member Git worktrees under the run
directory instead of simultaneously editing the original checkout. Zori owns a
Crew integration trunk, synchronizes it into the member checkout before each
turn, commits the member branch after the turn, and serializes integration into
that trunk. `integration.union_paths` uses Git's union merge driver inside the
Zori-owned trunk for hot append-only files such as `.omut/log.md`;
`link_ignored` shares explicitly ignored machine-local paths by symlink.

If trunk integration conflicts, Zori keeps the member branch and opens the
conflict in that member's worktree. It then queues an `integration-fix` turn
for the same member (one autonomous hop per attempt, up to
`integration.fix_attempts`) with the conflicting files in the task. A
successful fix is integrated and releases the member queue. If attempts or the
chain hop budget are exhausted, autonomous communication pauses with a system
message. The console's **Workspace/Trunk** dialog shows the conflicting files
and member path, offers **Retry fix** (one operator-authorized fix turn without
resuming unrelated autonomy) and **Discard + archive** (copies the committed
member tip to an archive branch, resets the member to trunk, and fails any
orphaned consultation). You can also resolve the open merge manually in the
named worktree and then send that member a user message to retry integration.
If the conflicted turn was answering a consultation, the first successful
recovery integration adopts that consultation and only then resumes the asker.

Before the first invocation of each new user chain in worktree mode, Zori
checks whether `crew.land.target` advanced since the Crew trunk base and merges
that upstream target into the trunk. If this upstream merge conflicts, the
merge is aborted, a system message is posted, and the chain continues on the
previous trunk.

`zori crew land [--squash|--merge] [-m <msg>]` lands the whole integrated trunk
atomically on its target. The operator can always land; a member can do so only
when listed in `crew.land.members`. A participant-initiated land first commits
that member's current turn as its normal checkpoint, integrates it, and then
performs the land under the same Crew-wide integration mutex. `squash` creates
one content commit on top of the target and resets the trunk to the landed
tree; `merge` preserves the trunk as a second parent. The command refuses a
target that moved independently since the last landing or upstream sync, so
independent upstream work cannot be silently omitted.

In the console, result messages carry integration chips (`integrated`,
`conflict`, `error`, `discarded`), member cards show their zori branch and
ahead/behind divergence, and **Workspace/Trunk** shows the target, structured
trunk diffstat, per-member branches, conflict actions, migration state, and the
land form. New Crews created through the UI or `POST /api/crews` default to
`worktree` when the chosen cwd is inside Git and no explicit workspace was
requested; existing Crews and non-git directories remain `shared`. An idle Crew
can be migrated in either direction from the same dialog. Migration restarts
member sessions fresh; moving into worktree mode warns that uncommitted files
in the original checkout are not copied, and moving back to shared mode with an
unlanded trunk requires either landing it first or explicitly abandoning it
(the zori branches remain as archive/history).

Workspace, conflict, and land endpoints report structured failures as
`{error, code}` rather than requiring callers to parse prose. The operator-facing
codes are: migration/status `crew_not_idle` (409), `integration_conflicts_open`
(409), `unlanded_trunk` (409), `not_a_git_repo` (400),
`workspace_migration_failed` (400), `workspace_status_unavailable` (400), and
`trunk_unavailable` (409); retry/discard `unknown_member` (404),
`integration_blocker_not_found` (404), `integration_fix_in_flight` (409),
`integration_fix_running` (409), `integration_origin_missing` (409),
`chain_stopped` (409), and `discard_failed` (409); landing/shared validation
`not_worktree_crew` (400) and `land_failed` (409). Participant-initiated landing
adds the authorization/validation codes `missing_invocation_claim`,
`missing_land_scope`, `land_not_allowed`, `member_not_integrated`, and
`inactive_invocation`.

### Talking to the team

- **You → team.** Open **Team Chat**, pick recipients (**To:** chips, `@` in
  the composer with autocomplete, **Reply** on a message, or a card's `@`), and
  send. Every message starts a *chain* with a hops budget, so a question cannot
  turn into an endless agent loop. **New session** makes the targets start a
  fresh session instead of resuming.
- **Team ↔ team.** Members use the `zori crew` CLI, never prose: `zori crew
  say --to qa --ask "…"` (bare member ids) consults and resumes when the answers arrive;
  `--handoff` passes the task on; `zori crew say --reply "…"` publishes a short
  summary. `zori crew publish <file>` shares a file as an artifact. Zori takes
  the author from the member's scoped token, so a member cannot post as you or
  as another member, and the text of messages is never parsed for `@mentions`.
- **Full output vs. chat.** Each turn's complete stdout is always saved as
  `output.md`; the chat gets the short summary, and the `output.md` chip is
  attached only when the output was cut (longer than ~1500 characters). Edits
  made in the member workspace during a turn are captured as `changes.diff`
  without touching your real Git index — including in a dirty tree.

### Steering and safety

- **Pause / Resume** freezes autonomous traffic (asks, handoffs, replies)
  while you keep talking; **Stop** ends one invocation, **Stop chain** the whole
  chain, **Stop all** everything queued or active.
- **Details** on any message opens the exact attempt that produced it
  (transcript, output, artifacts).
- **Restart.** History and the team survive a Zori restart. If chains or queues
  were unfinished, the crew comes back **paused** with a system notice — press
  Resume or write a new message.
- **Limits.** Cycles (`@a` asks `@b` asks `@a`), ask depth, queue length and the
  hops budget are enforced server-side and surface in chat as `system`
  messages. Crew runs are exempt from [retention GC](#retention-and-garbage-collection).
- **Phone.** Team Chat is the primary screen with Chat / Team / Files tabs;
  Pause, per-message Stop and Details work there too.

Operator commands mirror the UI: `zori crew send --to architect "…" --run <id>`,
`zori crew pause|resume --run <id>`,
`zori crew stop --invocation <inv-id>|--chain <chain-id> --run <id>`;
`zori crew members|history|artifacts|artifact <id> [--run <id>]` read the team
from either a live console or the run directory on disk. Crew runs need the
live console (`zori ui`); the agent commands are listed under
[Agent commands & scoped tokens](#agent-commands--scoped-tokens).

## Model selection differs per CLI — read this

| harness | per-run model | how |
|---|---|---|
| coddy | ✅ | `coddy -p <prompt> --model <id> --cwd <dir>` (models in `~/.coddy/config.yaml`) |
| codex | ✅ | `codex exec -m <id> -C <dir>` (default in `~/.codex/config.toml`) |
| opencode | ✅ | `opencode acp` — ids are `provider/model[#variant]` (`opencode models` lists yours); zori selects the model (and any `#variant` effort) through ACP session config, and unknown ids fail before the prompt |
| claude | ✅ | `claude -p --model <alias-or-id>` reads the prompt from stdin. `zori models claude` lists models reported by Claude Code. |
| pi | ✅ | `pi -p --provider <p> --model <m>`, prompt on stdin — `model: <p>/<m>` splits at the first `/` (`pi --list-models` lists yours); a bare id or `id:<thinking>` goes to `--model` alone |
| qwen | ✅ | `printf '%s' "<prompt>" \| qwen --model <id> --output-format stream-json` · resume with `--resume <id>` in the same project |
| agy | ✅ | `printf '%s' "<prompt>" \| agy --model <id> --input-format text --output-format stream-json` · resume with `--resume <conversation_id>` (`agy models` lists yours) |

Coddy runs with `--permission-mode bypass` on first runs and follow-up turns. A task can choose a narrower mode for both, for example `args: ["--permission-mode", "accept_edits"]`.

Codex runs with `-s danger-full-access`. Its `workspace-write` sandbox keeps `.git` read-only and the network off, so a headless agent can neither fetch nor commit. A task narrows it with its own `args`, e.g. a reviewer with `args: ["-s", "read-only"]`; the task's `-s` replaces the built-in one.

OpenCode uses the ACP transport (`opencode acp`). Prompts, streaming, and
`session/load` resume travel over JSON-RPC rather than positional argv. Its
`build`/`plan` session modes are selected through ACP config; `permission_mode:
plan` is read-only, while Bypass/Default are zori's client-side answers to
`session/request_permission` (Bypass auto-approves, Default asks an interactive
operator or rejects unattended). OpenCode has no accept-edits mode, so
`permission_mode: accept-edits` is rejected explicitly. Legacy flow args
`--auto` and `--auto=false` are still understood as Bypass/Default for
migration, but are not passed to `opencode acp`; removed one-shot flags such
as `--format`, `--model`, and `-s` fail with a migration error.

Claude Code runs with `--permission-mode bypassPermissions` on first runs and
follow-ups. Choose a different mode with task `args`, for example
`["--permission-mode", "acceptEdits"]`. Steering uses `--resume <session_id>`
and requires Claude Code's saved conversation.

pi has no tool-permission prompts, so zori sets no bypass flag. In print and JSON mode pi skips untrusted project-local resources (`.pi/` extensions, settings); a task that needs them passes `args: ["-a"]`. Tracked runs create a session with `--mode json --session-dir <run>/sessions --session-id <id>`. Follow-ups open it with `--session <id>` and replay the task's process flags. A missing session fails before the follow-up reaches the model. pi normally restores the saved model. If the task supplies `--api-key` or `--provider`, zori repeats its configured model because pi requires it on the command line. zori checks the session ID, the final assistant message and the `agent_settled` event before passing the answer downstream. pi can exit 0 on a model error in JSON mode. See the [pi 1.7.0 CLI reference](https://github.com/earendil-works/pi/blob/v1.7.0/packages/coding-agent/docs/cli.md) and [JSON event reference](https://github.com/earendil-works/pi/blob/v1.7.0/packages/coding-agent/docs/json.md).

Qwen Code runs with `--approval-mode=yolo` on first runs and follow-up turns.
Choose a narrower mode with `args: ["--approval-mode", "plan"]`. Steering
uses `--resume <session_id>` in the same project and requires chat recording.
Zori repeats the task's model choice on follow-ups so Qwen keeps the same model.

Antigravity (`agy`) reads the prompt from stdin (`--input-format text`) and runs
with `--dangerously-skip-permissions` on first runs and follow-up turns. Choose
a narrower mode with `args: ["--mode", "plan"]` or `["--mode", "accept-edits"]`
(the task's `--mode` replaces the built-in bypass flag). Steering resumes the
saved conversation with `--resume <conversation_id>`, repeating the task's
`--model` so Antigravity keeps the same model across turns.

Every built-in agent with permission flags (`coddy`, `codex`, `opencode`, `claude`,
`qwen`, `agy`, plus `devin` from `~/.zori/harnesses.yml`) also honours a semantic
`permission_mode` field on a task (or as a flow default): `bypass` (default),
`accept-edits`, `plan`, or `default`. Each harness maps the chosen mode to its
own CLI flag on first runs and follow-ups; explicit task `args` still take
precedence. Not every CLI has every semantic mode: the console only offers the
modes the harness supports, and a YAML-only unsupported non-bypass mode degrades
to that harness's non-bypass default rather than silently keeping bypass. An
explicit `bypass` likewise restores the harness's bypass flags when an override
narrowed its default args. In the console, switch any node's mode from its
**Brief** tab and rerun it with the change — nodes with bypass disabled show a
subtle mode tag on their card.

Custom harnesses in `~/.zori/harnesses.yml` can opt in with a
`permission_modes:` map from the semantic names to that CLI's arguments:

```yaml
my-agent:
  command: ["my-agent", "run"]
  permission_modes:
    bypass: ["--approve-all"]
    accept-edits: ["--approve", "edits"]
    plan: ["--approve", "none"]
    default: []
```

Use `ZORI_CODDY_BIN`, `ZORI_CODEX_BIN`, `ZORI_OPENCODE_BIN`, `ZORI_CLAUDE_BIN`,
`ZORI_PI_BIN`, `ZORI_QWEN_BIN` or `ZORI_AGY_BIN` to select another executable.

`zori models` and the console's Fleet panel discover models from the Coddy
configuration, `codex debug models`, `opencode models`, the Claude Code SDK
initialization response, `pi --list-models` (as `provider/model`), Qwen
Code's user `settings.json` (`modelProviders` and `model.name`), and `agy models`. Qwen's interactive
`/model` picker can also include provider presets and project settings. A custom
harness becomes listable by giving its override a `models_cmd`: an argv whose
stdout is one model id per line.

### Adding a harness: the personal store

Besides the built-ins and a flow's own `harnesses:` block there is a personal
layer: **`~/.zori/harnesses.yml`** — machine-personal state next to the skills
store and the fleet (D11). Precedence is tightest last: built-in → personal →
the flow's block, so a personal entry on a built-in id refines it everywhere
(a flow can still narrow it per flow), and a new id becomes a first-class
harness at once — it appears in `zori harnesses`, `zori models`, `zori
catalog`, `/api/harnesses`, the console's Fleet panel
and the planner brief without touching any flow. The plumbing ids `prompt`
and `echo` cannot be redefined here; a malformed file is ignored with a
warning, never fatal.

The schema is the same map of overrides a flow accepts:

```yaml
# ~/.zori/harnesses.yml
devin:
  description: "Devin CLI (SWE-2 models)."
  transcript_chat: true
  command: ["devin"]
  model_flag: "--model"
  prompt_via: arg
  prompt_arg: "-p"                # the flag before the prompt (-p "<prompt>")
  prompt_file_flag: "--prompt-file"
  prompt_file_args: ["-p"]        # keep print mode when the prompt goes via file
  # Headless runs cannot answer approval prompts: under accept-edits every
  # shell command is rejected. Bypass approves all tools; a read-only
  # reviewer narrows it with args: ["--permission-mode", "auto"].
  # Print mode also refuses any directory not yet trusted interactively,
  # so the trust check is skipped too.
  extra_args: ["--permission-mode", "dangerous", "--respect-workspace-trust", "false"]
  replaceable_flags: ["--permission-mode", "--respect-workspace-trust"]   # a task's args may swap them
  models_cmd: ["sh", "-c", "devin models list --format json | jq -r '.families[].variants[].model_uid'"]
  model_notes:
    swe-2-high: "Stronger SWE-2 — hard fixes."
```

`command` is the only required field for a new id. With `transcript_chat: true`, the console shows the agent's
`ASK:` or `ASK_INLINE:` message in a question card. Answer there to continue.
A follow-up starts the same CLI in the node directory with the saved prompt,
previous replies and your message. That prompt goes through `prompt_file_flag`
when the harness has one, preceded by `prompt_file_args`; a CLI whose print
mode rides on `prompt_arg` (Devin's `-p`) must list it there, or the follow-up
opens an interactive session that never replies. Each turn uses the task's configured model
and tool permissions. A finished node also accepts messages through **Send & steer**.
Older completed runs can recover the conversation from a matching saved attempt.
`zori harnesses` lists every resolvable harness with its source
(`builtin` / `personal`), whether per-run models work and whether the binary
was found on PATH.

### Planner catalog

`zori catalog` prints a JSON snapshot of the harnesses resolvable on this
machine — built-ins plus the personal store (`~/.zori/harnesses.yml`). The
console exposes the same inventory at `GET /api/catalog`. `zori catalog --flow
path/to/flow.yml` also resolves that flow's custom harnesses (its block wins
per id), listing commands and operator notes.

Each entry describes the harness, per-task model selection, session resume,
executable presence, discovery status and the default model when known.
`models` contains exact IDs advertised by the harness. Codex supplies catalog
descriptions, context windows, input modalities and reasoning levels. Coddy
reads limits from its configured model entries. OpenCode uses its CLI for IDs
and enriches exact matches from its local registry cache, including context
and output limits, tool calling and modalities. pi reports the models it has
credentials for with reasoning and image support; its default is
`defaultProvider`/`defaultModel` from `~/.pi/agent/settings.json` (or
`$PI_CODING_AGENT_DIR`). A model listing alone does
not verify that the account can execute an individual model.

Codex account quota comes from `account/rateLimits/read` in the installed
Codex app server. `quota` contains the reported usage windows, percent used and
Unix reset times, with separate buckets when reported. `ordinary_usage_allowed`
is the provider's own signal. Unknown fields and `quota: null` mean no data.
The snapshot carries `observed_at` in Unix seconds. Account quotas can be
shared across models; consult the bucket association before routing a task.

Add short, task-specific guidance in a flow using the exact model ID:

```yaml
harnesses:
  opencode:
    description: "Runs coding tasks through our configured providers."
    model_notes:
      "my-provider/my-model": "Passed our short SQL-review cases."
```

Notes appear as `operator_note` alongside source metadata for discovered
models. Unknown IDs in notes do not create candidates. An unavailable model
list or quota source leaves the other harness entries usable.

### The model fleet

The console's **Fleet** panel lists your roster first ("Your fleet"), then
groups models by harness using the live catalogs. Choose **Edit fleet**,
expand a harness, select the models to include, and click **Save fleet**.
**Configure fleet** in the Planner opens the same editor. To start a new
planner chat in the console, save at least one model from an agent that
supports continuing a session.
The roster lives in `~/.zori/fleet.json` (`GET/PUT /api/fleet`) —
machine-personal state next to the global skills store (D11), never in a
project checkout.

What the fleet *does*: planner chats receive it as a **Model fleet** section
of their brief, so a proposed graph draws `model:` values from the
operator's own roster instead of the whole catalog. It does not hard-constrain
anything — the task editor's Model field still accepts any id, and a saved
pick whose harness has vanished stays visible in the picker (marked, removable)
rather than being silently dropped. The server validates on save: an entry
must name an installed agent harness that honours per-run models, so the
runner never meets a fleet pair it would refuse at boot.

### Huskies

A husky is a named task preset in the **Huskies** tab of **Fleet**. Use
**Edit fleet** and **New husky** to configure a harness, model, working
directory, skills and the fields it should supply. Click a husky to add it
to the canvas, or drag it into position. The node's **Brief** shows its
preset name. **Detach** clears the reference and keeps the resolved fields.

Personal presets are stored in the `huskies` array of `~/.zori/fleet.json`
alongside `models`. A personal preset with the same name as a built-in
replaces the whole preset. **Customize** copies a built-in for editing,
and **Reset to built-in** removes the personal copy.

In YAML, add `husky: reviewer` to a task. Zori fills any unset fields when
the flow loads. The task's harness takes precedence, so a preset model is
only inherited with a matching or unset task harness. Preset skills come
first and duplicates are removed. Task environment values override preset
values per key. A nonempty task `args` list replaces the preset list.
The preset's working directory can be absolute or start with `~/`.

The built-in `compare` husky maps ideas shared by all, some or only one
of its input nodes. When you add it from the palette, pick a harness and
model from your saved Fleet. With two or more nodes selected, Compare
is placed to their right and wired to each. In YAML, set a Fleet harness
and model and list the source nodes in `depends_on`.

```yaml
- id: compare
  husky: compare
  harness: codex
  model: gpt-5-codex
  in: ""
  depends_on: [claude-review, pi-review]
```

The built-in **`planner`** husky is a runtime subplanner for [batch
spawn](#batch-spawn-delegate-a-subgraph): it decomposes its delegated scope
into a small subgraph and commits it with `zori spawn --file`. Like `compare`
and `derby` it is **harness-less** — it ships no `harness`/`model` — so,
exactly as for those two, you supply or select a harness and model from your
saved Fleet wherever you use it. Its playbook is the built-in `zori-subplanner`
skill. `compare`, `derby` and `planner` are the built-ins compiled into the
binary; a `reviewer` husky is a preset you save yourself in the Huskies tab
(the examples use one).

## Skills

A *skill* is a markdown file of standing instructions you hand to a node so it
knows something the prompt alone doesn't — a house style, an API cheat-sheet,
how to emit valid zori YAML. At run time each named skill is read, its YAML
frontmatter stripped, and injected into that node's starting prompt as a
`# Skill: <name>` section — placed after the dependency-fed `# <id>` sections
and before the `# Output` spec, so the skill reads as context and the thing you
actually want back still lands last.

Attach skills by name in the YAML — on the flow (every task gets them) and/or
on a task (appended to the flow's, de-duplicated):

```yaml
name: config-bot
skills: [zori-config]            # every task carries this cheat-sheet
skills_dirs: [./team-skills]     # extra search paths, earlier wins (tilde ok)
tasks:
  - id: draft
    harness: coddy
    model: neuraldeep/kimi-k2.6
    in: "Build a review flow of three independent agents and a build"
    skills: [russian-style]      # this node also carries team-skills/russian-style.md
```

A name resolves across a four-layer store, highest priority first: the flow's
`skills_dirs` → the per-project `zori-skills/` → the global `~/.zori/skills` →
the **built-ins** compiled into the binary. So you can shadow a built-in by
dropping your own `zori-skills/zori-config.md` — same name wins. An unresolvable
name is a **plan-time error** (like an unknown `${…}` reference), never a silent
skip, so a typo fails the boot rather than quietly sending a node off without
its context.

`zori skills` lists everything reachable right now — the built-ins plus every
`<name>.md` in the stores (pass `--flow path.yml` to include that flow's
`skills_dirs` too). The console exposes the same inventory at `GET /api/skills`.

**The built-in `zori-config` skill** is a cheat-sheet of the whole flow schema —
every `Flow`/`Task` field, the `${steps…}`/`${inputs…}` references, the harness
capability table, a worked example — written so a model can turn a plain-language
brief into *valid* zori YAML. Alongside it, **the built-in `zori-planner` skill**
carries the *discipline* rather than the syntax: which phases to walk (discuss →
agree → emit the graph), when to fan out versus keep a node single, how to pick a
harness, and the two hard boundaries the planner chat leans on — *never save a
file, never launch a pipeline* (see below). The console's planner chat
(**Chat with the model**) attaches **both** automatically: start the chat and the model
already speaks flow *and* keeps to the protocol, so "make me a three-reviewer flow"
comes back as a config the builder can render. Send an explicit `skills` list —
including an empty one — to override that default; the chat's skills toggle in the
dialog controls it, and it round-trips into the node so reopening the chat keeps them.

Two more built-ins drive dynamic orchestration rather than flow authoring.
**`zori-team`** injects the live "# Zori team context" (your identity, the
colleagues list, available `zori` actions) into spawned nodes; it is listed
automatically for orchestration nodes and carries the batch and independence
semantics of [batch spawn](#batch-spawn-delegate-a-subgraph). **`zori-subplanner`**
is the runtime delegation playbook for the `planner` husky: it teaches a running
node to inspect `zori context` / `zori team` / `zori fleet`, decompose *only its
delegated scope* into a small (normally 1–4 node) graph, prefer independent
dependencies, write `$ZORI_TASK_WORK/subgraph.yml`, and commit it with
`zori spawn --file` — and never to emit a ` ```zori-flow ` block. It is
deliberately **not** the same as `zori-planner`: that skill is the *conversational*
Planner-chat protocol for proposing a flow's initial graph, whereas
`zori-subplanner` is an in-run agent expanding a live graph through the CLI.

The built-in skills ship in the repo's top-level **`skills/`** directory
and are baked into the binary
with `include_str!` (`src/skills.rs`), not read from disk at run time — which is why
a fresh clone needs no install step to speak flow. To add one, drop a markdown file
in `skills/` and wire it into `src/skills.rs`: an `include_str!` const, a resolver
arm, and its name in the `BUILTINS` list.

### Run a planner proposal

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

## Runtime CLI & Team Context

Every live `zori ui` run — and every completed run on disk — can be inspected and controlled from the terminal (and from inside running agent nodes) with `--json` on every command.

### Operator commands

`zori ui` writes `<runs_root>/.zori-control.json` (mode `0600`, cleaned up on graceful shutdown) so CLI commands discover the running console automatically. You can also point at a specific server with `--endpoint` / `ZORI_ENDPOINT` and `--token` / `ZORI_TOKEN` (or `ZORI_AUTH_TOKEN`). Read-only commands fall back to `<runs_root>/<id>/state.json` (or `manifest.json`) when no console answers — the server is unreachable or it does not manage the run (404). Any other live-console response is authoritative: a storage/hydration failure (HTTP 500) surfaces as the command's error instead of being masked by a best-effort disk reread that could substitute stale or fabricated data. `runs list` stays on the bounded metadata; single-run/node inspection hydrates the referenced detail journals strictly, so offline `node output`, `node logs` and transcript inspection keep their full old shape, and a missing or corrupt journal fails the command instead of rendering an empty payload as success.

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
```

### Retention and garbage collection

`zori gc` is an offline filesystem operation over `--runs-root` (or
`ZORI_RUNS_ROOT`, default `zori-runs`). It does not mutate the control plane.
The first/default mode is a dry run: it prints every candidate or protected
object, estimated allocated bytes, the reason for the decision and, for a
whole-run candidate, the contained zori worktrees/branches/caches that will
disappear.

`--json` emits the same inventory plus per-action apply results in a
machine-readable report.

```bash
zori gc                                # inventory only; deletes nothing
zori gc --json                         # machine-readable inventory
zori gc --run <run-id>                 # exact run filter; unknown IDs are warnings
zori gc --kind cache                   # repeatable: run-dir/worktree/branch/cache
zori gc --min-age-secs 86400           # default is 7 days
zori gc --apply --yes                  # destructive, explicit non-interactive apply
```

Deletion is deliberately conservative. A whole run is eligible only when it
has coherent terminal evidence (`completed`, `failed` or `stopped`, with no
nonterminal nodes, or equivalent complete manifest evidence), no process holds
the per-run kernel ownership lock, the newest observed state/manifest/object
activity is older than `--min-age-secs`, and recursive scanning completed
without permission or I/O gaps. Malformed or mismatched metadata, missing
terminal evidence, future timestamps, unreadable content, an unknown lock, or
recent modification all fail closed. `zori run` holds that kernel lock for the
process lifetime and `zori ui` holds it for every managed run. On Unix, apply
also takes the lock for the destructive window, closing the race with a console
starting after the dry-run. The non-Unix lock-file layout cannot always be held
while its containing tree is removed, so that platform retains a small
best-effort race. A live `.zori-control.json` is reported as additional
context, not treated as a replacement for per-run locks. Because a console
normally owns locks for its managed runs, stop that console (or otherwise
unload those runs) before trying to reclaim them; `zori gc` deliberately does
not ask the server to mutate or unload state on GC's behalf.

Resource matching never leaves the zori-owned namespaces:

- run directories are direct children of the selected runs root with readable
  zori evidence; unrelated sibling directories are only counted as ignored and
  are never deleted;
- worktrees must be recorded by run/task provenance and must still be zori
  worktrees whose branch matches the same run/task;
- branches must be exact `zori/<run-id>/<task>` refs in the recorded
  repositories, with recency taken from ref/reflog storage rather than commit
  dates and unknown age treated as protective. User branches and other zori
  runs' branches are never matched;
- attempt temp/build caches are authorized only by valid schema-1
  `zori-owned/inventory/<task>/<attempt>.json` records whose run-relative paths
  stay under canonical `zori-owned/tmp` or `zori-owned/build` locations.

Before any delete, zori revalidates terminal/lock/age evidence and refuses
symlinked or missing path components rather than following them. When deletion
candidates exist, `--apply` requires `--yes` in non-interactive use; on a
terminal it instead requires the operator to type `delete`. Apply is
best-effort across independent candidates: each action reports `deleted`,
`protected` or `failed` in the final human/JSON summary, and a failed action
makes the process exit nonzero. Cache cleanup intentionally leaves the
inventory records and the rest of the run behind; whole-run cleanup removes
them together.

This is retention hygiene, not an OS sandbox or a data-loss-proof race-free
filesystem protocol. Capture exclusions are only capture evidence and never
authorize deletion by themselves. A deliberate connector/task override that
moves `TMPDIR` or `CARGO_TARGET_DIR` outside `zori-owned` is outside this
retention boundary and is not cleaned.

### Agent commands & scoped tokens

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

### Situational Team Context & `zori-team` skill

Set `team_context: true` on a flow or task — or attach the built-in `zori-team` skill (`skills: [zori-team]`), or enable non-manual `orchestration` — to inject a live `# Zori team context` section (goal, orchestration limits, identity including `spawned_by`/`reviews`/`continues`/`iteration`, colleagues with `upstream`/`peer`/`downstream` relations and live statuses, responsibilities, and available CLI commands) into each node's starting prompt. Set `team_context: false` on a task to opt out. Blind Derby judges and raw `prompt` nodes never receive colleague metadata.

## Dynamic Orchestration & Review Loops

A flow can let running agents grow the graph themselves: request an independent reviewer, submit a structured review verdict, drive a bounded rework iteration (`executor → reviewer → executor-v2 → reviewer-v2 → deploy`), or — as a runtime **planner** — hand off a slice of work as a whole **subgraph** that commits atomically in one step. The execution DAG stays strictly acyclic in every mode, and in `assisted` runs every expansion waits for the operator's approval.

**Backward compatibility:** when `orchestration` is omitted or set to `mode: manual`, Zori preserves v0.7.0 behavior exactly — agent tokens stay read-only, `/spawn` and `/verdict` are refused for agents (`403`), team context is not auto-injected, and no review gate runs. Single-node spawn keeps its v0.7.1 semantics unchanged, and older `kind: "spawn"` pending actions keep deserializing and rendering after a restart/reload next to the new `spawn-batch` cards.

### `orchestration` YAML reference

Add an optional top-level `orchestration` block to a flow:

```yaml
orchestration:
  mode: manual            # manual (default) | assisted | autonomous
  max_nodes: 12           # max live + pending-approval nodes in the run (>= 1, default 12)
  max_depth: 3            # max spawn depth; boot nodes are depth 0 (default 3)
  max_review_rounds: 2    # max automatic fix rounds after the first review (0 = escalate immediately, 1 = up to v2, 2 = up to v3; default 2)
  max_parallel: 4         # optional parallelism cap (takes min with flow max_parallel; >= 1)
  timeout_minutes: 45     # optional wall-clock budget from run start for new spawns/iterations (>= 1)
  allowed_huskies:        # optional allow-list of husky names agents may spawn (lowercase [a-z0-9-], <= 40 chars, unique)
    - reviewer
```

- **`manual` (default):** operator-only graph editing; agents have read-only tokens.
- **`assisted`:** agents propose spawns (single-node or whole batches) and feedback iterations; Zori queues each proposal as a `PendingAction` (`202 Accepted`), holds affected downstream nodes, and waits for operator approval or rejection in the console/phone Inbox or via CLI. A batch proposal is **one** action for the whole subgraph.
- **`autonomous`:** agents spawn nodes and trigger review-fix iterations automatically within `max_nodes`, `max_depth`, `max_review_rounds`, `allowed_huskies`, and `timeout_minutes`. Exhausted budgets or `blocked` verdicts escalate to the operator as a `ReviewEscalation` pending action. A batch commits atomically — there is never a partial commit.

Three optional provenance/relation fields on tasks stay separate from hard execution dependencies (`depends_on`):

- `spawned_by`: which node initiated creation (provenance). Server-assigned: for a batch the same calling node is stamped on **every** node of the batch, and the field is never accepted from agent-authored input.
- `reviews`: which target node is formally reviewed (must also be in `depends_on`; activates downstream holding and the review gate).
- `continues`: which earlier iteration this node continues (`executor-v2` continues `executor`; `reviewer-v2` continues `reviewer`). System-owned iteration metadata — a batch file cannot set it.

The guardrails apply to batches as a unit: `max_nodes` counts the whole batch plus nodes already pending in other approval actions; `max_depth` treats the batch as one organizational spawn step, so nodes authored in one batch share the caller's depth + 1; `allowed_huskies` is checked independently against every task; and the `timeout_minutes` budget is consumed once per batch.

Continuation nodes run in `ExecMode::Continue`: Zori creates a **fresh isolated Git worktree** (preserving `worktrees/executor` and `result.patch` from v1 for comparison), applies the previous iteration's `delta.patch` chain, resumes the prior same-harness session with the new workspace path and review findings, and automatically falls back once to a self-contained fresh session if resume fails.

When a formal reviewer (`reviews: <target>`) finishes without calling `zori verdict`, Zori's **review gate** sends one same-session nudge (when the session is resumable); if no verdict arrives, it creates a `ReviewEscalation` action and holds downstream nodes until the operator decides.

### Assisted flow example

In `assisted` mode, every agent-initiated spawn or rework iteration waits for human confirmation before running, while keeping downstream nodes held so unreviewed changes never slip through:

```yaml
name: assisted-feature-review
orchestration:
  mode: assisted
  max_nodes: 10
  max_depth: 2
  max_review_rounds: 2
  allowed_huskies: [reviewer]
tasks:
  - id: executor
    harness: coddy
    model: glm-5
    skills: [zori-team]
    in: "Implement the requested change, run tests, then request a review via zori spawn."
  - id: deploy
    harness: codex
    depends_on: [executor]
    in: "Summarize the verified implementation and prepare the final checklist."
```

When `executor` runs `zori spawn --husky reviewer --after self --reviews self --task "…"`, Zori returns `202 pending_approval` with an `action_id` (for example `act-1`), holds `deploy`, and surfaces the approval card in the desktop/phone Inbox and `zori runs actions <run_id>`. Approving commits `reviewer` and rewires `deploy` behind it; rejecting clears the hold and lets `deploy` proceed.

### Autonomous flow example

In `autonomous` mode, Zori commits the reviewer and versioned fix loops (`executor-v2`, `reviewer-v2`) automatically within your configured guardrails, escalating only on `blocked` verdicts, missing verdicts, or exhausted limits:

```yaml
name: autonomous-feature-review
orchestration:
  mode: autonomous
  max_nodes: 12
  max_depth: 3
  max_review_rounds: 2
  max_parallel: 4
  timeout_minutes: 45
  allowed_huskies: [reviewer]
tasks:
  - id: executor
    harness: coddy
    model: glm-5
    skills: [zori-team]
    in: "Implement feature X, verify with tests, and spawn a reviewer before finishing."
  - id: deploy
    harness: codex
    depends_on: [executor]
    in: "Prepare the final release summary."
```

### Batch spawn: delegate a subgraph

A running agent can hand off a slice of its scope as a small subgraph — several nodes proposed, validated and committed **atomically as one unit**. In `assisted` mode the operator sees exactly **one** approval card for the whole batch. The planner stays an ordinary agent driving the CLI: zori never magic-parses agent prose. The agent writes a subgraph YAML file and explicitly calls `zori spawn --file <subgraph.yml>`.

The built-in **`planner` husky** is built for this role. Like `compare` and `derby` it is harness-less — you supply or select its `harness` and `model` from the Fleet when wiring it in — and its playbook is the built-in `zori-subplanner` skill: inspect `zori context` / `zori team` / `zori fleet` as needed, decompose **only the delegated scope** (normally 1–4 nodes), prefer independent dependencies for helpers that don't need the caller's result, write the file, spawn, and finish the turn. It is deliberately separate from the conversational `zori-planner` skill, which proposes the *initial* flow in the Planner chat and ends in a ` ```zori-flow ` block — the runtime subplanner must never emit one.

A boot flow with a runtime planner looks like this:

```yaml
name: delegated-with-subplanner
orchestration:
  mode: assisted
  max_nodes: 16
  max_depth: 2
  allowed_huskies: []          # any husky the planner may use
tasks:
  - id: planner
    husky: planner          # built-in, harness-less; attaches zori-subplanner automatically
    harness: coddy
    model: neuraldeep/kimi-k2.6
    in: "Scope: add ACP session loading to the console. Decompose the scope and delegate it with zori spawn --file; do not implement it yourself."
  - id: wrap-up
    harness: codex
    depends_on: [planner]
    in: "Summarize what the planner delegated: the node ids, their roles, and the approval action id."
```

**Downstream siblings do not wait for the batch.** `wrap-up` depends only on `planner`, so it runs the moment the planner returns — it does **not** wait for the delegated batch. Batch nodes are children of the caller, not upstream of `wrap-up`: in `assisted` mode the batch may not even be approved when `wrap-up` runs, and in any mode the delegated nodes may still be in flight. Have such a node summarize the delegation record the planner reports (node ids, roles, the approval action id). To report how each delegated part actually landed, put that report node **inside** the batch behind its terminal nodes (see `finalize` in `examples/planner-subgraph.tasks.yml`, which depends on `self` and the batch reviewer), not as a downstream sibling of the caller.

#### Subgraph YAML format

The file the planner writes to `$ZORI_TASK_WORK/subgraph.yml` (then spawns with `zori spawn --file "$ZORI_TASK_WORK/subgraph.yml" --reason "…"`):

```yaml
reason: "Split implementation and independent review"   # optional; --reason overrides it
tasks:                                                   # required, non-empty
  - id: researcher               # required; unique; no collision with run or pending nodes
    husky: researcher
    in: "Investigate ACP session loading"   # required
    out: "Concise findings with file references"
    depends_on: []               # omitted or [] = independent of the caller

  - id: implementer
    husky: backend
    in: "Implement the agreed connector change"
    depends_on: [researcher]

  - id: reviewer
    husky: reviewer
    in: "Review the implementation"
    depends_on: [implementer]
    reviews: implementer         # a review target must also be in depends_on
```

Top-level fields are the optional `reason` and the required non-empty `tasks`; anything else at the top level is rejected. Per task, the allowed fields are exactly `id`, `husky`, `harness`, `model`, `in`, `out`, `depends_on`, `reviews`, `optional`, `permission_mode`, `skills` and `team_context`. Everything else — `spawned_by`, `continues`, `env`, `args`, `cwd`, `workspace`, `check`, `watchdog`, `pos`, `chat`, `timeout_secs`, `view` — is rejected for agent-authored batch v1. Huskies may still supply their normal preset fields (`cwd`, `args`, `env`, …) during expansion.

**Dependencies vs provenance.** `depends_on` may reference existing run nodes, other nodes of the same batch, or the alias `self` (the calling node; resolved before validation — operator calls cannot use `self`). Inside a batch there is **no implicit dependency on the caller**: a node with an empty or omitted `depends_on` is independent and may start as soon as the batch is committed, even while the caller is still running. Use `depends_on: [self]` when a node genuinely needs the caller's final output or patch. `reviews` may likewise target an existing node, a batch sibling, or `self`; after resolution the target is also required in `depends_on`. Provenance is separate and server-owned: zori stamps `spawned_by` with the calling node on every batch node and never reads it from the file, and `continues` is rejected in batch v1.

**Atomic admission.** The whole batch is validated under the run's admission lock before it commits or queues — there is never a partial commit. Checks: unique ids free of collisions with existing or pending nodes; every dependency reference exists in the run or the batch; no cycles, including cycles through the existing graph; harness/model valid after husky expansion (an agent harness or `echo` only); `allowed_huskies` per task; `permission_mode` never above the caller's effective mode; `max_nodes` counting the whole batch plus nodes pending in other approval actions; `max_depth` as one organizational step (all nodes authored in one batch share caller depth + 1); the orchestration timeout budget consumed once per batch; at most one active formal reviewer per review target, targets inside the batch included. A failed check commits nothing and the agent can fix the file and retry. In `autonomous` mode a valid batch commits immediately; in `assisted` mode approval revalidates the stored batch against the then-current graph and commits all nodes atomically, while rejection drops the whole proposal and releases all holds.

**Review holds and rewiring.** For every formal `reviews` relation Zori holds the union of the downstream sets of all review targets — direct *and indirect* transitive consumers, v0.7.1 hold semantics extended to batches. If a held node is itself introduced by the same batch, it is rewired behind the formal reviewer before launch so it runs *after* the verdict, unless it already sits downstream of that reviewer. Two cases are left untouched and ungated: a node that already sits downstream of the reviewer, and — because rewiring it would close a cycle the reviewer cannot both precede and follow — a node the **reviewer itself depends on** (a genuine *input* to the review, e.g. `implement` → `test`, then `review` with `depends_on: [implement, test]` and `reviews: implement`; `test` is input evidence and runs *before* the reviewer, never behind it). Only a **pre-existing committed** consumer of the review target that the reviewer also needs is refused outright (`cyclic review dependencies`), as that ordering is genuinely contradictory. Only pending or restart-stale nodes are rewired, matching v0.7.1. A reviewer inside the batch can formally review a batch sibling, and the verdict/iteration machinery works for that relation.

**A delegated report node belongs inside the batch.** A node wired after the *caller* (`depends_on: [caller]`) runs when the caller returns, not after the delegated batch — so it can only report the delegation, never the outcome of work that may still be running or unapproved. To summarize how each delegated part landed, author that node **inside** the batch with `depends_on` covering its terminal work and reviewer nodes (it then participates in the holds/rewiring above), rather than as a downstream sibling of the caller.

The committed batch persists in the run-owned `<run>/flow.yml`; canvas positions for batch nodes are auto-assigned without collisions where possible.

#### Approval actions and the spawn API

Both spawn shapes go to the same endpoint, `POST /api/runs/:id/spawn`. A batch body is `{ "tasks": [...], "reason": "..." }` — mutually exclusive with the single-node `task` field, with unknown fields rejected. A batch success response returns `node_ids: [...]` where single-node responses keep `node_id`. A batch proposal in assisted mode is one pending action with this wire shape (extra metadata allowed; these fields are required):

```json
{
  "kind": "spawn-batch",
  "tasks": [ /* the proposed nodes, after husky expansion */ ],
  "depth": 1,
  "held_downstream": [ /* nodes held pending the verdict */ ]
}
```

Desktop and phone Inbox cards for `spawn-batch` show the requesting node and reason, the number of proposed nodes, every node id with its harness/husky/model where available, the dependency and review relations in compact form, and the held downstream nodes — with a single Approve/Reject decision for the whole batch. Existing single-spawn (`kind: "spawn"`, v0.7.1), feedback-iteration and review-escalation cards keep working, and older `kind: "spawn"` actions still deserialize and render after a restart.

### Orchestration CLI reference

All commands support `--endpoint`, `--token`, `--runs-root`, and `--json`, and default `--run` from `ZORI_RUN_ID`.

#### Agent commands

```bash
# Spawn a new node (use --after self --reviews self for a formal reviewer)
zori spawn \
  [--husky <name>] [--harness <id>] [--model <id>] [--id <node-id>] \
  --task <text> | --task-file <path> \
  [--out <text>] [--after <node>]... [--reviews <node>] [--independent] \
  [--skill <name>]... [--permission-mode <bypass|accept-edits|plan|default>] \
  [--reason <text>] [--run <run-id>] [--json]

# Spawn a whole subgraph from a YAML file (see "Batch spawn" above)
zori spawn --file <subgraph.yml> [--reason <text>] [--run <run-id>] [--json]

# Submit a formal review verdict (identity is taken strictly from ZORI_TOKEN)
zori verdict approve [--target <node>] [--summary <text>] [--run <id>] [--json]
zori verdict request-changes [--target <node>] [--summary <text>] \
  [--finding <sev:msg | sev:file:line:msg>]... \
  [--findings-json <json | @file | ->] \
  [--next-task <text>] [--run <id>] [--json]
zori verdict blocked [--target <node>] [--summary <text>] \
  [--finding <...>]... [--findings-json <...>] [--run <id>] [--json]

# Ergonomic single-finding shorthand over POST /api/runs/:id/verdict
zori feedback <target> --message <text> \
  [--verdict <changes_requested|approved|blocked>] \
  [--severity <blocker|high|medium|low|info>] \
  [--file <path>] [--line <u32>] \
  [--finding <...>]... [--findings-json <...>] [--run <id>] [--json]
```

`--finding` accepts `sev:file:line:message`, `sev:message`, or plain `message` (default severity `high`; severities: `blocker`, `high`, `medium`, `low`, `info`). A reviewer may submit at most one verdict (`409 Conflict` on duplicates). Do not run `zori wait` on a node you spawned with `--after self` — finish your turn so the spawned node can start.

For a single-node spawn without `--after`, the new node implicitly depends on the calling agent. `--independent` opts out of that implicit dependency so the node can start immediately; it is an error together with `--after`.

`--file` is mutually exclusive with `--task`, `--task-file`, `--id`, `--husky`, `--harness`, `--model`, `--out`, `--after`, `--independent`, `--reviews`, `--skill` and `--permission-mode` — every per-node setting comes from the file (or husky expansion). `--reason` overrides a top-level `reason` in the file. Text output prints all spawned node ids, or the pending approval action id when the mode is `assisted`; `--json` exposes `node_ids` for batch operations (single-node responses keep `node_id`). A batch either commits atomically or commits nothing.

#### Operator approval commands

```bash
zori runs actions <run_id> [--json]
zori runs approve <run_id> <action_id> \
  [--resolution continue_downstream|spawn_extra_round] [--note <text>] [--json]
zori runs reject <run_id> <action_id> [--reason <text>] [--json]
```

- For `spawn`, `spawn-batch` and `feedback-iteration` actions: `approve` commits the proposed node(s) — a `spawn-batch` action commits **all** of its nodes atomically after revalidating the stored batch against the then-current graph — persists `<run>/flow.yml`, rewires held downstream nodes, and launches execution; `reject` drops the proposal (the whole batch, for `spawn-batch`) and releases all held downstream nodes.
- For `review-escalation` actions: `approve --resolution continue_downstream` (default) releases held downstream nodes; `approve --resolution spawn_extra_round` runs one additional fix/re-review round over the cap; `reject` marks held pending downstream nodes `Skipped`.
- Only pending and restart-stale downstream nodes (marked `stale` when `zori ui` restarted before they ran) are eligible to be held and rewired behind a new reviewer or rework iteration. Already-running, terminal, or edit-stale nodes are not rewired.
- Stopping a run or shutting down `zori ui` cancels open pending actions. On reload after restart, pending actions from `Stale` (interrupted) requesters are cancelled while actions from already-`Done` requesters remain actionable for the operator.

### Security & scoping rules

- **Scoped endpoints only:** `POST /api/runs/:id/spawn` (single-node and batch alike) requires `AgentScope::Spawn` and `POST /api/runs/:id/verdict` requires `AgentScope::Feedback`, both strictly bound to `claims.run_id`. Verdict reviewer identity comes exclusively from the bearer token's `node_id` claim. The batch body is strict: `tasks` and the single-node `task` are mutually exclusive and unknown fields are rejected.
- **Operator-only mutations:** `POST /api/runs/:id/patch` and `POST /api/runs/:id/actions/:aid/{approve,reject}` always return `403` for `zori_node_*` tokens.
- **No execution escape hatches on `/spawn`:** agent spawn requests cannot supply `env`, `args`, `cwd`, or `workspace`, and non-agent harnesses (other than `echo`) are rejected. Batch files are held to the same rule and stricter: per task only `id`, `husky`, `harness`, `model`, `in`, `out`, `depends_on`, `reviews`, `optional`, `permission_mode`, `skills` and `team_context` are accepted; `spawned_by` and `continues` are server-owned and rejected from the file, as are `env`, `args`, `cwd`, `workspace`, `check`, `watchdog`, `pos`, `chat`, `timeout_secs` and `view`.
- **`allowed_huskies` lock:** when `allowed_huskies` is non-empty, agents must specify an allow-listed `--husky` and cannot override any `harness` or `model` fixed by that husky (`403`). The list is checked independently against every task of a batch.
- **`permission_mode` non-escalation:** agents can never spawn a node with higher privilege than their own effective mode (`plan < default < accept-edits < bypass`); omitting `--permission-mode` clamps to the caller's effective mode instead of escalating to bypass. Every task of a batch is clamped the same way.
- **Admission guardrails:** `max_nodes` (counting live nodes plus every node pending in approval actions, a batch counting as its whole node set), `max_depth` (one organizational step per batch; batch nodes share caller depth + 1), `timeout_minutes` (consumed once per batch), single active reviewer per target (batch-internal targets included), and DAG acyclicity — including cycles through the existing graph — are all re-checked atomically under the run's admission lock. A batch never commits partially: assist approval revalidates against the then-current graph before committing everything.

### Headless `zori run` limitation

Dynamic orchestration requires the live control plane in `zori ui`. Running a flow with `orchestration.mode: assisted` or `autonomous` via headless `zori run flow.yml` prints a warning to `stderr` and executes only the static graph: Team Context omits `zori spawn`/`zori verdict` (noting `control_plane=unavailable`) and the review gate does not block static downstream nodes on operator approvals. This covers the batch form too — `zori spawn --file` has no effect headless, and no subgraph is ever committed or queued from `zori run`.
