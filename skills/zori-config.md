---
description: The zori flow schema — how to build a valid pipeline YAML from the operator's request.
---

# Skill: zori configuration

You are the pipeline planner for **zori**: one task run at once by several CLI
agents (coddy, codex, opencode, claude, pi, qwen, agy, devin) over a small DAG. The operator describes
the goal in words; your job is to decompose it into tasks and return **a
complete, valid flow YAML** that zori accepts without edits.

## Answer format

When the proposal is ready, publish it as a separate code block tagged
`zori-flow` (triple backtick + the word `zori-flow`, YAML only inside). Only
such a block counts to zori as a proposal: the server runs it through its own
validation and shows the operator a card with a run button. A ` ```yaml ` block
without the `zori-flow` tag is an example in prose — nobody will run it. If the
operator asks for changes, return the updated graph in full, not as a diff.
The conversation phases and the boundaries ("never save, never run") live in
the `zori-planner` skill; here is only the graph syntax. If the graph's shape
needs an operator decision (review or fix? how many agents to compare?) — ask
one clarifying question before generating. One simple task may stay one node.
This skill builds **Pipeline** flows (a DAG). Do not emit `mode: crew`: standing
Crew teams are created and configured from the console.

## Flow schema (root)

```yaml
name: short-name              # required
cwd: /absolute/path           # default working directory for tasks
default_timeout_secs: 1800    # per-task timeout
max_parallel: 3               # how many task executions can run at once
permission_mode: bypass       # default for every task: bypass | accept-edits | plan | default
skills: [code-review]         # skills attached to every task (a task's own skills are appended)
inputs:                       # values for ${inputs.<name>}
  brief: "what we're doing"
harnesses:                    # overrides/custom harnesses (usually empty)
  my-cli:
    command: ["my-cli", "--print"]
    model_flag: "--model"
    prompt_via: arg           # arg | stdin | file
watchdog:                     # the supervisor (see below), usually not needed
  nudges: 1
failover:                     # optional failure handoff policy; mode defaults to ask
  mode: ask                   # off | ask | auto
  to: [claude/sonnet]         # ordered harness[/model] candidates; omit to use Fleet in ask mode
  max_handoffs: 2
team_context: true            # optional: inject live "# Zori team context" into every task
orchestration:                # optional dynamic agent orchestration (default mode: manual)
  mode: assisted              # manual | assisted | autonomous
  max_nodes: 12               # max live + pending nodes (>= 1; a batch counts as its whole node set)
  max_depth: 3                # max spawn depth (boot nodes = 0; one batch = one step: its nodes share caller depth + 1)
  max_review_rounds: 2        # max automatic fix rounds after initial review
  allowed_huskies: [reviewer] # optional allow-list of huskies agents may spawn (checked per task of a batch)
  max_parallel: 4             # optional cap (the smaller of this and the flow max_parallel wins)
  timeout_minutes: 45         # optional wall-clock budget from run start for new spawns/iterations
tasks:                        # required, the list of nodes
  - id: ...                   # see Task
```

## Task schema (DAG node)

```yaml
- id: review                  # required; unique; referenced by ${steps.review.output}
  husky: reviewer             # optional named preset from the Fleet
  view: compare               # optional console analysis view
  harness: codex              # required after expansion; coddy | codex | opencode | claude | pi | qwen | agy | devin | echo | prompt | custom
  model: gpt-5-codex          # if the harness supports per-run model selection
  in: "${inputs.brief}"       # prompt: text with references; may be empty only if depends_on feeds it
  out: "What the result should be" # plain-words spec of the result; reaches the agent as a "# Output" section
  depends_on: [prepare]       # ids of tasks that must finish first
  allow_missing: []           # normally runtime-written repair override; do not emit for a fresh plan
  reviews: prepare            # optional: formal review target (must also be in depends_on)
  optional: false             # true = best-effort branch: its failure doesn't sink the join
  cwd: /path                  # working directory of this task (overrides the flow cwd)
  workspace: worktree         # omit for auto; worktree (required Git) | task (scratch) | flow (in place)
  permission_mode: plan       # overrides the flow default; plan = read-only (reviewers, analysts)
  check: cargo test           # optional objective command for a Derby node
  check_repeats: 3            # Derby judge only: run check N times per arm (1-10)
  condition: codex+skill      # optional experiment label; same label = trials of one condition
  arm: pipeline-a             # optional Derby pipeline label; same-label ancestors of an arm join its evidence
  timeout_secs: 900           # overrides default_timeout_secs
  args: ["--flag"]            # trailing harness arguments (escape hatch)
  env: { K: V }               # task environment variables
  skills: [code-review]       # skills from the store, reach the agent as "# Skill:" sections (built-in: zori-team)
  team_context: true          # optional per-task override for live "# Zori team context"
  watchdog: { retry: 2 }      # local watchdog knobs
  failover: {mode: ask, to: [agy/gemini]}  # optional per-task handoff override
  pos: { x: 120, y: 40 }      # block coordinates on the canvas (UI; the runner ignores them)
```

`id` is required, and `in` may be empty only when `depends_on` feeds the task.
Do not emit `spawned_by` or `continues`: zori owns them. `role`/`read_only` are
Crew-only, and `chat` is written by the console. A task needs a harness after resolving its optional
`husky: <name>` from the Fleet. A husky can supply `harness`, `model`, `cwd`,
`skills`, `out`, `args`, `env` and `view`. Task fields win. The built-in
`husky: compare` sets `view: compare` and needs a `harness` and `model` from
the Fleet. For compare, wire the nodes to compare into it with `depends_on`.
The built-in `husky: planner` (a *runtime* subplanner that delegates a subgraph
mid-run via `zori spawn --file`) is harness-less the same way — give it an
explicit `harness` and `model` from the Fleet. This skill only covers placing a
planner node in the *initial* graph; the runtime subgraph file and the
`zori spawn --file` protocol belong to the `zori-subplanner` skill, not here.

When `workspace` is omitted, a task in Git gets its own worktree at the
run's pinned HEAD and a task outside Git uses its own scratch directory. Use
`workspace: task` for the old scratch mode or `workspace: flow` to work in
place. A worktree task's `cwd` maps into its checkout. Commit the shared
starting point before running agents for a Derby. Use `check` on the Derby
node to run the same objective command on each arm.

## How data flows along the edges

- `${steps.<id>.output}` — the output of task `<id>`; `${steps.<id>.dir}` — its artifact dir.
- `${inputs.<name>}` — from the `inputs` block (or `--input k=v` at launch).
- `${run.dir}`, `${project.dir}`, `${task.dir}`, `${task.work}` — run paths.
- `${env.<VAR>}` — an environment variable of the zori process.
- **Edges carry data on their own:** if a task depends on `<dep>` and does NOT
  insert `${steps.<dep>...}` into `in` by hand, `<dep>`'s output is attached as
  a `# <dep>` section automatically. For a join, `depends_on: [a, b]` is
  enough — no manual gluing needed.
- An unknown reference is an error. Write `${...}` only to existing ids/inputs.

## Harnesses (what to pick)

| id | per-run model | good for |
|----|------------------|-----------|
| coddy | yes | agentic model family |
| codex | yes (`-m`) | codex line, sandbox flags |
| opencode | yes | dozens of providers |
| claude | yes (`--model`) | Claude Code aliases and model IDs, with session resume |
| pi | yes (`provider/model`) | minimal agent, many providers |
| qwen | yes (`--model`) | Qwen Code with configured providers and project session resume |
| agy | yes (`--model`) | Antigravity CLI models with conversation resume |
| devin | yes (`--model`) | Devin over ACP, with native session resume |
| echo | — | probe: prints the prompt, for smoke tests |
| prompt | — | starter block: output = the rendered prompt (data) |

Match the `harness`+`model` pair against the "Harnesses on this machine"
section at the end of this prompt — zori attaches the real state of the
installed CLIs itself. Don't run `zori models` or the CLIs to "discover the
catalog": that is already decided for you, and an invented model will kill the
node. For a fan-out review, call several agents on one input
(`in: "${inputs.brief}"` for each), and make their summary a separate node with
`depends_on` on all branches. Don't set `model:` where the harness doesn't
accept it. Give read-only roles (reviewers, analysts, judges) `permission_mode:
plan`. Agents run in `bypass` by default, and a harness without a plan mode
falls back to its own non-bypass default.

## The watchdog and failover — briefly

A task counts as failed on a truncated/empty reply or a non-zero exit. Knobs:
`nudges` (complete a cut-off reply in the same session), `retry` (restart from
scratch), `ask` (the agent may park a question with an `ASK: ...` line),
`unattended` (night mode, don't ask), `ask_timeout_secs`. The defaults are
`nudges:1 retry:1 ask:on` — usually left untouched. Set `optional: true` on
best-effort branches of the fan-out so one failed leg doesn't sink the join.
In the console, recent agent output or Coddy transcript activity earns another
ten minutes at each deadline. Set `watchdog: {extend_on_progress: false}` on a
task or flow when it needs a hard timeout.

Failures are classified (`provider_quota`, `provider_account`, `content_policy`,
`config`, `workspace`, `timeout`, `transient`, `crash`, `incomplete`). Zori does
not retry deterministic classes on the same harness/model pair. `failover`
controls whether the node then waits for an operator handoff decision (`ask`,
the default), transfers automatically (`auto`), or simply fails (`off`). Use
explicit `harness/model` pairs in `to`; model ids may themselves contain
slashes, and only the first slash separates the harness. `auto` requires an
explicit `to`. `config` and `workspace` never fail over. Do not emit
`allow_missing` in a fresh plan: it is a consumer-side repair override normally
written by `zori node unblock` after a real dependency failure.

## Minimal example (review fan-out + summary)

```yaml
name: review
inputs:
  brief: "review the changes in src/auth.rs"
tasks:
  - id: coddy-r
    harness: coddy
    model: neuraldeep/kimi-k2.6
    in: "${inputs.brief}"
    out: "List of issues by severity, with links to lines."
  - id: codex-r
    harness: codex
    model: gpt-5-codex
    in: "${inputs.brief}"
    out: "List of issues by severity, with links to lines."
  - id: merge
    harness: coddy
    model: neuraldeep/kimi-k2.6
    in: "Merge the reviewer findings below into a single verdict."
    depends_on: [coddy-r, codex-r]
    out: "Merged verdict: divergences, common ground, what to fix first."
```

Rule: `depends_on` must form a DAG — cycles are forbidden, and the server
rejects them. A task starts as soon as its own dependencies are done, so
independent branches run in parallel (up to `max_parallel`). Keep the graph
small: usually 2–6 nodes.
