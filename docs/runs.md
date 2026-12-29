# Runs on disk

Every run — headless `zori run` and the console alike — leaves a complete, inspectable record: the rendered prompts, outputs, patches, diffstats and per-attempt metadata. This page describes that layout, the metrics zori reports, and how to reclaim disk space safely.

## Run directory layout

Each run writes a tree under the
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

* Run ids are millisecond stamps, monotonic in-process — back-to-back boots
  never share a directory.

* `state.json` is intentionally bounded. Transcripts, ACP thoughts, tool-call payloads, final output and stderr are appended to each node's `activity.jsonl`; `state.json` keeps counts, previews and the journal boundary needed to render and recover a run. Older runs that kept those fields inline are migrated on first load. The journal's commit and recovery contract is documented for contributors in [Architecture › Run state and the activity journal](architecture.md#run-state-and-the-activity-journal).

A Crew run uses the same tree with a few additions: each member turn's attempt
directory also holds `output.md` (the full stdout), `changes.diff` +
`diffstat.json` (what the turn changed; `upstream.json` when the agent pulled in
commits that were not its own) and `published/` (files shared with
`zori crew publish`). In worktree mode, `worktrees/<member>/` are the member
checkouts, `worktrees/.trunk/` is the Zori-owned integration trunk and
`crew-trunk.json` records its state. See [Crew](crew.md).

Prompts can reference these paths — see [Flow files › References](flows.md#references-in-prompts).

## Run provenance

`state.json` may carry an `origin` object recording *how* the run was born:

- `{"kind": "template", "path": "<file>"}` — booted from a flow file;
  `path` is relative to the console's flows root when the file lives inside
  it, otherwise the path as given. This covers saved pipelines, `mode: crew`
  teams and [saved team templates](crew.md#saving-a-team).
- `{"kind": "judge", "runs": ["<run-id>", …], "name": "<exp>"}` — a
  `zori derby --runs` judge run comparing whole pipeline runs (see
  [Compare and Derby](compare-and-derby.md)).

Runs created on the canvas or from a manifest have no `origin`. For
classification the console groups runs into **Teams** (Crew), **Pipelines**
(everything else) and **Research** (judge runs, including legacy
`run-derby:*` runs that predate `origin`). `GET /api/runs` exposes both
fields on each summary: `origin` (omitted when absent) and `section`
(`team` | `pipeline` | `research`); `GET /api/flows` reports each saved
flow's `mode` (`pipeline` | `crew` | `experiment`, `null` when the file cannot be parsed).

## Metrics

The run state API exposes `nodes[<id>].metrics` with elapsed wall seconds,
attempts, nudges, retries, ASK count, timeouts, the latest verdict, token usage
and USD cost where reported. Token and cost totals use the available CLI
events. Unreported values are JSON `null`, displayed as “n/a”.

## Retention and garbage collection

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
