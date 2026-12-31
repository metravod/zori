# Crew: a standing team with a Team Chat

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

## Worktree isolation, integration, and landing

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

## Talking to the team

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

## Saving a team

A live Crew can be kept as a reusable team template: `POST
/api/runs/:id/crew/save` with `{"name": "<slug>", "overwrite": false}` reads
the run's `flow.yml` snapshot, forces `mode: crew`, validates it and writes
`<flows-root>/<name>.yml` (the name defaults to the crew's flow name,
slugified like a saved pipeline). The console's **Save team** action uses the
same endpoint. The file opens like any `mode: crew` flow — **New ▸ New Crew**
from it — and boots with a `template` [origin](runs.md#run-provenance).

Errors are structured: `flow_exists` (409, unless `overwrite`), `not_crew`
(400), `no_flow_snapshot` (400), `invalid_flow_snapshot` (400) and
`invalid_crew_spec` (400). The saved file is a clean re-serialisation of the
parsed flow — runtime keys and the snapshot's `# zori run:` header do not
carry over.

## Retrying a failed invocation

When a member fails on provider quota, account or connectivity errors, the
operator can re-arm the same work instead of retyping it: `POST
/api/runs/:id/crew/invocations/:inv_id/retry` (operator-only). Only
`failed` invocations qualify — `done`, `stopped` and `cancelled` return 409
`invocation_not_failed`, an unknown id 404 `unknown_invocation`, a busy
member 409 `member_busy` and a stopped chain 409 `chain_stopped`.

The retry clones the failed invocation's trigger message, chain, hop index
and `fulfills_ask_id`, so ask routing and hop accounting stay intact — when
it completes, its reply reaches the original asker through the normal
`reply` path. It always starts a fresh session and is queued at the head of
the member's queue; a second retry of the same trigger is rejected with a 409
conflict while one is queued or running (`retry_in_flight`, or `member_busy`
once the retried member is active). A `system` message records the retry in
Team Chat.

An optional JSON body swaps the member's harness/model first — the crew
failover path for "the subscription ran out":

```json
{"harness": "claude", "model": "sonnet"}
```

Absent fields keep the member's current pair; `"model": null` clears it. The
pair is validated like any member edit (`invalid_pair`, 400) and applied
through the ordinary pending-task update — the member's session is reset and
the run's `flow.yml` snapshot is persisted, so the new pair survives a
restart.

## Steering and safety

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
  messages. Crew runs are exempt from [retention GC](runs.md#retention-and-garbage-collection).
- **Phone.** Team Chat is the primary screen with Chat / Team / Files tabs;
  Pause, per-message Stop and Details work there too.

Operator commands mirror the UI: `zori crew send --to architect "…" --run <id>`,
`zori crew pause|resume --run <id>`,
`zori crew stop --invocation <inv-id>|--chain <chain-id> --run <id>`;
`zori crew members|history|artifacts|artifact <id> [--run <id>]` read the team
from either a live console or the run directory on disk. Crew runs need the
live console (`zori ui`); the agent commands are listed under
[Agent commands & scoped tokens](cli.md#agent-commands--scoped-tokens).
