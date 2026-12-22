# Dynamic orchestration and review loops

A flow can let running agents grow the graph themselves: request an independent reviewer, submit a structured review verdict, drive a bounded rework iteration (`executor → reviewer → executor-v2 → reviewer-v2 → deploy`), or — as a runtime **planner** — hand off a slice of work as a whole **subgraph** that commits atomically in one step. The execution DAG stays strictly acyclic in every mode, and in `assisted` runs every expansion waits for the operator's approval.

**Backward compatibility:** when `orchestration` is omitted or set to `mode: manual`, Zori preserves v0.7.0 behavior exactly — agent tokens stay read-only, `/spawn` and `/verdict` are refused for agents (`403`), team context is not auto-injected, and no review gate runs. Single-node spawn keeps its v0.7.1 semantics unchanged, and older `kind: "spawn"` pending actions keep deserializing and rendering after a restart/reload next to the new `spawn-batch` cards.

## `orchestration` YAML reference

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

## Assisted flow example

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

## Autonomous flow example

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

## Batch spawn: delegate a subgraph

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

### Subgraph YAML format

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

### Approval actions and the spawn API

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

## Orchestration CLI reference

All commands support `--endpoint`, `--token`, `--runs-root`, and `--json`, and default `--run` from `ZORI_RUN_ID`.

### Agent commands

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

### Operator approval commands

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

## Security & scoping rules

- **Scoped endpoints only:** `POST /api/runs/:id/spawn` (single-node and batch alike) requires `AgentScope::Spawn` and `POST /api/runs/:id/verdict` requires `AgentScope::Feedback`, both strictly bound to `claims.run_id`. Verdict reviewer identity comes exclusively from the bearer token's `node_id` claim. The batch body is strict: `tasks` and the single-node `task` are mutually exclusive and unknown fields are rejected.
- **Operator-only mutations:** `POST /api/runs/:id/patch` and `POST /api/runs/:id/actions/:aid/{approve,reject}` always return `403` for `zori_node_*` tokens.
- **No execution escape hatches on `/spawn`:** agent spawn requests cannot supply `env`, `args`, `cwd`, or `workspace`, and non-agent harnesses (other than `echo`) are rejected. Batch files are held to the same rule and stricter: per task only `id`, `husky`, `harness`, `model`, `in`, `out`, `depends_on`, `reviews`, `optional`, `permission_mode`, `skills` and `team_context` are accepted; `spawned_by` and `continues` are server-owned and rejected from the file, as are `env`, `args`, `cwd`, `workspace`, `check`, `watchdog`, `pos`, `chat`, `timeout_secs` and `view`.
- **`allowed_huskies` lock:** when `allowed_huskies` is non-empty, agents must specify an allow-listed `--husky` and cannot override any `harness` or `model` fixed by that husky (`403`). The list is checked independently against every task of a batch.
- **`permission_mode` non-escalation:** agents can never spawn a node with higher privilege than their own effective mode (`plan < default < accept-edits < bypass`); omitting `--permission-mode` clamps to the caller's effective mode instead of escalating to bypass. Every task of a batch is clamped the same way.
- **Admission guardrails:** `max_nodes` (counting live nodes plus every node pending in approval actions, a batch counting as its whole node set), `max_depth` (one organizational step per batch; batch nodes share caller depth + 1), `timeout_minutes` (consumed once per batch), single active reviewer per target (batch-internal targets included), and DAG acyclicity — including cycles through the existing graph — are all re-checked atomically under the run's admission lock. A batch never commits partially: assist approval revalidates against the then-current graph before committing everything.

## Headless `zori run` limitation

Dynamic orchestration requires the live control plane in `zori ui`. Running a flow with `orchestration.mode: assisted` or `autonomous` via headless `zori run flow.yml` prints a warning to `stderr` and executes only the static graph: Team Context omits `zori spawn`/`zori verdict` (noting `control_plane=unavailable`) and the review gate does not block static downstream nodes on operator approvals. This covers the batch form too — `zori spawn --file` has no effect headless, and no subgraph is ever committed or queued from `zori run`.
