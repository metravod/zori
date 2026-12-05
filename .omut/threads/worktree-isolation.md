---
status: done
updated: 2026-12-05
by: codex/GPT-6
---
# Per-task Git worktrees

**Goal:** Let parallel agents edit separate checkouts and deliver their changes to a join.
**Implemented on `feature/derby`:** Git tasks start in separate retained worktrees at the run's pinned base. Ordinary dependencies pass patches in declared order. Attempts keep their own patches, and accepted work is available on a named branch. Explicit in-place and scratch modes keep their original cwd rules.

**Verified:** Real-Git tests cover pinning across a mid-run commit, required and optional patch conflicts, untracked and binary edits, retry resets, and retained branch contents. A three-arm live run checked the same base, distinct worktrees, and patch and branch recovery through the console. [Derby integration record](derby.md#integration-verification-on-2026-12-05)
