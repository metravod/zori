# Flow files

A *flow* is a YAML file that describes a graph of tasks. Each task gives one
prompt to one CLI agent (a *harness*) and optionally a model. Edges
(`depends_on`) carry data: a downstream task sees its inputs' results, and in a
Git repository it also receives their code changes as patches.

You rarely have to write a flow by hand: the console saves every canvas as a
flow file (`--flows-root`, default `zori-flows/`) and copies the effective graph of
each run to `<run>/flow.yml`. A flow file is still the portable form — commit
one and replay it headlessly with `zori run`.

```sh
zori run flow.yml --dry-run                     # print the plan and each argv; spawn nothing
zori run flow.yml --input prompt="fix the bug"  # run headless in the terminal
zori ui flow.yml --input prompt="…"             # run it in the console
```

## A minimal flow

```yaml
name: fanout-review
cwd: .                       # project the tasks work in
max_parallel: 2
inputs:
  prompt: "Review the current diff for correctness bugs"

tasks:
  - id: codex-review
    harness: codex
    permission_mode: plan    # read-only reviewer
    in: "${inputs.prompt}"
    out: "Findings only: each bug with file:line and a one-line fix."

  - id: claude-review
    harness: claude
    model: sonnet
    permission_mode: plan
    in: "${inputs.prompt}"

  - id: join
    harness: codex
    depends_on: [codex-review, claude-review]
    in: "Merge both reviews into one deduplicated list."
```

`join` needs no explicit references. Each dependency's result is appended to its
prompt under a `# <id>` heading. Use `${steps.<id>.output}` to place a result at
an exact spot instead. A dependency referenced that way is not appended again.

More complete examples live in [`examples/`](../examples/). The
[offline echo flow](../examples/smoke-echo.yml) exercises the DAG mechanics without
spending tokens.

## Flow fields

| field | default | meaning |
|---|---|---|
| `name` | required | Name of the flow; prefixes run directory names. |
| `mode` | `pipeline` | `pipeline` (a DAG) or `crew` (a standing team, see [Crew](crew.md)). |
| `cwd` | zori's cwd | Default working directory or repository for tasks. |
| `inputs` | — | Named values for `${inputs.<name>}`. `--input k=v` overrides or adds. |
| `max_parallel` | all ready tasks | Cap on concurrently executing tasks. A node parked on a question holds no slot. |
| `default_timeout_secs` | `1800` | Per-task timeout. |
| `permission_mode` | `bypass` | Default agent permission mode: `bypass`, `accept-edits`, `plan`, `default`. See [Permission modes](harnesses.md#permission-modes). |
| `watchdog` | on | Supervision defaults: nudges, retries, questions. See [Supervision](supervision.md). |
| `failover` | `mode: ask` | Failure handoff policy: candidates, mode, handoff budget. See [Failover](supervision.md#failure-classes-and-failover). |
| `skills` | — | Skills attached to every task. See [Skills](skills.md). |
| `skills_dirs` | — | Extra skill search directories, highest priority first. |
| `harnesses` | — | Per-flow harness overrides or additions (same schema as [`~/.zori/harnesses.yml`](harnesses.md#adding-a-harness-the-personal-store)). |
| `team_context` | auto | Inject the live `# Zori team context` into prompts. See [Runtime CLI](cli.md#situational-team-context--zori-team-skill). |
| `orchestration` | `manual` | Let running agents spawn reviewers and subgraphs. See [Dynamic orchestration](orchestration.md). |
| `crew` | — | Crew settings (only with `mode: crew`). See [Crew](crew.md). |
| `tasks` | required | The task list. |

## Task fields

| field | meaning |
|---|---|
| `id` | Unique id; used in `depends_on`, `${steps.<id>…}` and as the Crew `@name`. |
| `harness` | Which CLI agent runs the task (built-in or custom id). A `husky` can supply it. |
| `model` | Model id passed to the harness. Its meaning is harness-specific; see [Model selection](harnesses.md#model-selection-differs-per-cli--read-this). |
| `in` | The prompt. Literal text with optional [references](#references-in-prompts). It may be empty only when dependencies feed the task. |
| `out` | Plain-language description of the expected result, appended as an `# Output` section. |
| `depends_on` | Ids this task waits for. Each one's result is fed into the prompt and, in Git, its patch into the worktree. |
| `allow_missing` | Subset of `depends_on` whose terminal non-`done` result may be replaced by an explicit missing-output placeholder; normally written by `zori node unblock`. Their patches are not inherited. |
| `optional` | When `true`, a failure of this task does not skip its dependents. They get an explicit "did not complete" placeholder instead of its output. |
| `cwd` | Per-task working directory; overrides the flow `cwd`. |
| `workspace` | `worktree`, `task`, `flow`, or omitted (automatic). See [Workspaces](workspaces.md). |
| `permission_mode` | Per-task permission mode; overrides the flow default. |
| `timeout_secs` | Per-task timeout; overrides `default_timeout_secs`. |
| `args` | Extra CLI arguments; some replace the harness's own flags (for example Codex's `-s`). |
| `env` | Environment variables for this task's process only. |
| `skills` | Skills for this task, appended to the flow's (deduplicated). |
| `watchdog` | Per-task supervision overrides; unset fields inherit. |
| `failover` | Per-task failure-handoff overrides; unset fields inherit the flow policy. |
| `team_context` | Per-task override for the team-context section. |
| `husky` | Named task preset that fills unset fields. See [Huskies](harnesses.md#huskies). |
| `view` | Console rendering: `compare` or `derby` (normally set by the husky). |
| `check` | Objective check command for a Derby judge. See [Derby](compare-and-derby.md#judge-implementations-with-derby). |
| `check_repeats` | Derby judge only: run `check` this many times per arm (1–10, default 1). |
| `condition` | Free-form experiment label on an arm; arms sharing it are trials of one condition in a Derby dossier. |
| `arm` | Derby only: pipeline label. Every task sharing the label that is an ancestor of a Derby arm's sink joins that arm; the judge sees the stages as bounded per-node evidence. See [Derby](compare-and-derby.md). |
| `reviews`, `continues`, `spawned_by` | Orchestration relations. See [Dynamic orchestration](orchestration.md). |
| `role`, `read_only` | Crew-only: member role description and the read-only marker. |
| `pos`, `chat` | Written by the console (canvas position, bound planner chat). The runner ignores them. |

## Failure handoff and skipped-node repair

`failover` uses the same shape at flow and task level; task fields override the
flow defaults. `mode` is `off`, `ask` (default) or `auto`; `to` is an ordered
list of `harness` or `harness/model` candidates; `max_handoffs` defaults to 2;
`on` defaults to the failover-eligible failure classes. The execution semantics
are in [Supervision](supervision.md#failure-classes-and-failover).

```yaml
failover:
  mode: ask
  to: [claude/sonnet, opencode/zai-coding-plan/glm-5.1]
  max_handoffs: 2
  on: [provider_quota, provider_account, content_policy, incomplete, transient, timeout, crash]
```

When a dependency fails, its skipped consumers can be repaired instead of
restarting the whole graph. A skipped node's brief may be edited while it is
still skipped, including narrowing `depends_on` (removing edges, never adding
or reordering them). Alternatively `zori node unblock` writes an
`allow_missing` override for selected terminal non-`done` dependencies. Such a
dependency feeds the explicit missing-output placeholder and its workspace
patch is not applied. The run-owned effective flow is persisted before the
in-memory repair is applied; if that write fails, the unblock request fails
without changing the node. If the producer is later repaired, skipped consumers
that still depend on it return to `pending` automatically; already completed
downstream work still becomes `stale` rather than being silently rerun.

## References in prompts

Unknown references are an error at plan time, never a silent empty string.

| reference | value |
|---|---|
| `${inputs.<name>}` | A flow input (`inputs:` merged with `--input`). |
| `${steps.<id>.output}` | A dependency's result (or the explicit placeholder of a failed `optional` / `allow_missing` dependency). |
| `${steps.<id>.dir}` | That task's artifact directory, e.g. `${steps.a.dir}/work/note.txt`. |
| `${run.dir}` | The run directory. |
| `${project.dir}` | The flow `cwd` (or zori's own). |
| `${task.dir}` | This task's artifact directory. |
| `${task.work}` | This task's working directory (the worktree root in worktree mode). |
| `${env.<VAR>}` | An environment variable of the zori process. |

Child processes also receive `ZORI_RUN_DIR`, `ZORI_TASK_DIR`, `ZORI_TASK_WORK`,
`ZORI_PROJECT_DIR`, `ZORI_RUN_ID`, `ZORI_NODE_ID` and the
[zori-owned execution environment](workspaces.md#zori-owned-execution-environment).

## How the prompt is assembled

The starting prompt of a task is built in this order:

1. `in`, with references resolved;
2. one `# <id>` section per dependency not referenced explicitly;
3. one `# Skill: <name>` section per attached skill;
4. the `# Output` section from `out`;
5. zori's protocol preamble: the `ASK:` question convention, or the
   "nobody will answer" text in unattended mode (see [Supervision](supervision.md)).

The fully rendered prompt is saved per attempt as `prompt.txt`.

## Failure semantics

A failed required task skips its dependent branches; independent branches keep
running. Readiness is evaluated per node, so a task starts as soon as its own
inputs are done and a slot is free. It does not wait for unrelated siblings.
`optional: true` turns a dependency into a best-effort input.

## Headless vs. console

`zori run` and `zori ui` share one execution engine: supervision, retries,
questions and artifacts are the same. In the terminal a blocking question
prints `ASK:` and waits on stdin. With stdin redirected, the run continues
unattended. Features that need a live control plane — Crew, dynamic
orchestration (`assisted`/`autonomous`) and agent-side `zori` commands — work
only under `zori ui`. See
[Headless `zori run` limitation](orchestration.md#headless-zori-run-limitation).
