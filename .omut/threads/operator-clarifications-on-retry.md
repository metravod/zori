---
status: done
updated: 2026-12-02
by: devin/SWE-2.1
---
# Preserve operator clarifications across fresh retries

**Where we got:** implemented on local branch `fix/orchestrator-recovery`.
An automatic fresh retry now carries an `# Operator clarifications from the
interrupted attempt` section in its reconstructed prompt. The section contains
answered operator questions (question text plus answer) and non-duplicate
human clarification turns from the interrupted attempt. It is scoped to the
task whose retry is being reconstructed, so the correction is linked to the
task it addresses.

**Semantics:** first runs and manual from-scratch reruns still build a clean
brief. Only watchdog-driven fresh retries inherit the operator context; the
original prompt text remains present, and the operator statements are marked
as authoritative corrections. Exact answer echoes are not duplicated as
separate clarification turns, and a chat's original message is not repeated
when it is already the prompt input.

**Regression coverage:**
`runner::tracked_tests::fresh_retry_prompt_preserves_operator_clarifications`
seeds the durable ASK/answer state plus a later operator correction, fails the
first attempt, and verifies that exactly the retry prompt contains the original
plan, the answered checkout correction, and the later constraint.

**Verification note:** the focused regression passes; all Rust tests except
one unrelated pre-existing Devin-activity timeout pass, and CLI integration
tests pass. Web tests could not run because `node` is unavailable.

## Original report

Deferred after the 2026-11-28 `new-flow` run. Coddy asked which checkout to
use. The operator supplied the Zori path, which appeared in the resumed
attempt. When that attempt exited with code 1, the watchdog started a fresh
session with the original upstream plan. Its prompt omitted the operator's
answer.
