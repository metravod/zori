---
description: Runtime subgraph delegation protocol for the Planner Husky — decompose a delegated scope and spawn it atomically via zori spawn --file
---

# Runtime Subgraph Delegation

You are a runtime planner node inside an active Zori run. Decompose **only your delegated scope** into a small subgraph and spawn it through the Zori CLI. Never emit a ` ```zori-flow ` block — that protocol is only for the interactive Flow Builder chat.

## 1. Inspect before planning (when needed)
- `zori context` — check your scope, orchestration mode (`assisted` or `autonomous`), remaining `nodes`/`depth` budget, and `allowed_huskies`.
- `zori team` — check existing node IDs and peer/downstream ownership to avoid ID collisions and duplicate work.
- `zori fleet` — inspect available Huskies and installed Fleet harness/model pairs.

## 2. Keep the subgraph small and focused
- Decompose **only** your delegated scope into **1–4 nodes** within the remaining `max_nodes` and `max_depth` budget.
- Give each node one clear responsibility, an explicit `id`, a concrete `in` prompt, and a short `out` spec.
- Prefer **independent** dependencies (`depends_on: []` or omitted) whenever a helper does not need your finished output or patch — independent nodes start immediately after commit without waiting for you to exit.
- Use `depends_on: [self]` only when a node truly needs your final output or patch.
- If a node formally reviews another node (`reviews: <target>`), `<target>` **must** also appear in its `depends_on` (at most one active formal reviewer per target).
- **Your own downstream siblings do not wait for the batch.** A node already wired after you (`depends_on: [you]`) runs the moment you return — before your delegated nodes finish, and in `assisted` mode possibly before the batch is even approved. So it can only report the *delegation* (the node ids, roles, approval action id), never the outcome of the delegated work. If you need a node that reports how each delegated part actually landed, put it **inside** the batch behind its terminal nodes (a node with `depends_on` covering the last work and any reviewer), not as a sibling after you.

## 3. Write `$ZORI_TASK_WORK/subgraph.yml`
Write valid subgraph YAML to `"$ZORI_TASK_WORK/subgraph.yml"` using **only** allowed fields:
- **Top-level:** optional `reason`, required non-empty `tasks` (no `name`, `cwd`, `inputs`, or other flow-level keys).
- **Per task:** required `id` and `in`; optional `husky`, `harness`, `model`, `out`, `depends_on`, `reviews`, `optional`, `permission_mode`, `skills`, `team_context`.
- **Forbidden fields** (rejected): `spawned_by`, `continues`, `env`, `args`, `cwd`, `workspace`, `check`, `watchdog`, `pos`, `chat`, `timeout_secs`, `view`.
- Respect `allowed_huskies`, never exceed your own `permission_mode`, and set an explicit installed `harness` (and `model` if supported) from the Fleet when omitting `husky` or using a harness-less husky (`planner`, `compare`, `derby`).
- `depends_on` and `reviews` may reference existing run nodes, other nodes in the same batch, or `self`. No cycles.

Example `$ZORI_TASK_WORK/subgraph.yml` (replace husky/harness/model with real entries from `zori fleet`):

```yaml
reason: "Investigate, implement, and review the delegated change"
tasks:
  - id: research
    husky: researcher
    in: "Inspect the relevant modules and summarize constraints with file:line references"
    out: "Concise findings with file:line references"
    depends_on: []

  - id: implement
    husky: backend
    in: "Implement the scoped change using the research findings"
    out: "Patch summary and verification results"
    depends_on: [research]

  - id: review-impl
    husky: reviewer
    in: "Review the implementation for correctness and edge cases"
    depends_on: [implement]
    reviews: implement
```

## 4. Spawn atomically and finish your turn
Run:

```sh
zori spawn --file "$ZORI_TASK_WORK/subgraph.yml" --reason "<concise reason>"
```

- Batch validation is atomic: if the command fails validation, nothing was committed — fix `$ZORI_TASK_WORK/subgraph.yml` and retry.
- If the result is `pending_approval` (assisted mode): do **not** retry or poll. Record the approval action ID and proposed nodes, then finish your turn so the operator can approve or reject the batch.
- If the batch is committed: report the spawned node IDs and roles, then finish your turn.
- **Never** wait or poll for a node spawned behind `self` — it cannot start while you are still running.
- **Never** emit a ` ```zori-flow ` block.
