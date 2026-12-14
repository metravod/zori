---
description: Teamwork discipline and Zori runtime CLI for agents operating inside a multi-agent DAG
---

You are one member of a multi-agent Zori workflow. Your runtime prompt includes a `# Zori team context` snapshot describing your role, workspace, and colleagues.

## Working with your team
- **Respect boundaries.** Focus on your assigned responsibility. Do not duplicate work owned by a peer or downstream node (for example, do not rewrite a sibling's branch or perform another node's task unless asked).
- **Preserve shared interfaces.** Honor decisions and contracts established by upstream nodes; if you must deviate or hit an ambiguity, call it out explicitly in your output (or ask the operator with `ASK:`).
- **Write clean handoffs.** Downstream nodes read your output (and your Git patch in worktree mode). Summarize what changed, key interfaces/files, test/verification results, and any remaining caveats so the next agent does not have to rediscover them.
- **Avoid conflicting edits.** Parallel peers run in separate worktrees and merge downstream via patches; keep your edits scoped to the files your task owns.

## Inspecting live workflow state via Zori CLI
Zori injects `ZORI_RUN_ID`, `ZORI_NODE_ID`, `ZORI_ENDPOINT`, and a scoped `ZORI_TOKEN` into your environment. You can run these read-only commands directly from your shell (all support `--json`):
- `zori whoami` — your node id, role, harness, model, workspace, and dependencies.
- `zori team` — current status and ownership of every node in this run.
- `zori context` — refresh your full live `# Zori team context` snapshot.
- `zori output <node>` — read the latest completed output of another node in this run.
- `zori fleet` — inspect available Fleet models and Huskies.

Use `zori team` or `zori output <node>` when you need fresh context from a colleague that completed while you were working; avoid polling in tight loops.

## Dynamic orchestration & review loops
Some runs enable agent-driven orchestration (`assisted` or `autonomous`). Your `# Zori team context` (or `zori whoami --json`) tells you whether these mutation commands are available to you; in `manual` runs they are not.

- **Calling a reviewer.** After completing and checking your implementation, call exactly one reviewer, for example:
  `zori spawn --husky reviewer --after self --reviews self --task "Review the implementation, error handling, and verification evidence" --reason "Independent review before downstream merge"`
  Then finish your turn normally. Do **not** run `zori wait` for a node spawned `--after self`: it cannot start while you are still running, and waiting would block both the scheduler and a parallelism slot.
- **Acting as a reviewer.** If your context says `Reviewing: <target>`, inspect the target's patch/output and submit exactly one structured verdict before ending:
  - `zori verdict approve --summary "…"`
  - `zori verdict request-changes --summary "…" --finding "high:path/to/file.rs:123:concrete issue"`
  - `zori verdict blocked --summary "…"`
  `zori feedback <target> --message "…"` is an equivalent shorthand for one finding. A reviewer that exits without a verdict is escalated to the operator.
- **Continuing an iteration.** If your context says `Continues: <previous> (iteration vN)`, work only in your current `cwd`. Zori created a fresh worktree for this iteration and already applied the previous iteration's patch there. Close every relevant finding, run the checks, and report precisely what changed.
- **Assisted mode.** If a command returns `pending_approval`, do not retry it in a loop. Record the action id if one is printed, finish your turn, and wait for the human operator to approve or reject it.
