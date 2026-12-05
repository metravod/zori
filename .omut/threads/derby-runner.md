---
status: active
updated: 2026-12-05
by: codex/GPT-6
branch: feature/derby-runner
---
# Derby runner handoff

Worktrees are the default inside Git. The manifest pins each repository's base, and the runner applies completed dependency patches in order. Explicit in-place and scratch modes retain their working directory rules. Ordinary tasks inherit changes. Derby and Compare read their arms independently, so competing edits cannot prevent a judge from starting.

Each Git attempt has `changes.patch` and `diffstat.json`. The task directory holds `worktree.json`, the `branch` and `base` markers, and the accepted `result.patch` and `result.json`. Provenance markers live with the artifacts so they cannot collide with repository files or enter a patch. The cleanup instructions use `worktrees/README.md` so the filename cannot collide with a sanitized task id. A successful capture also publishes its tree to `zori/<run-id>/<task>`, including captured edits the agent left uncommitted.

`GET /api/runs/:id` includes server-collected node metrics. Codex usage comes from completed-turn events. Claude Code, OpenCode, pi and Qwen Code use structured best-effort events. Unavailable CLI usage stays null. A disposable HTTP smoke verified the dry-run paths, base pin, two isolated arms, patch/stat, result branch and the distinction between reported zero and missing usage.

Verification passed: rustfmt, Clippy with `-D warnings`, 319 library tests, five CLI tests and ten web suites.

## Next step

Integrate A, B and C in the order in the [Derby contract](derby.md). Keep A's workspace and metrics execution boundaries and resolve B's derby pre-step and gate around them. Verify the artifact handoff, blind judging, checks, downloads and dashboard together in the integration smoke.
