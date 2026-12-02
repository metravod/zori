---
status: done
updated: 2026-12-02
by: devin/SWE-2.1
---
# Preserve operator clarifications across fresh retries

**Where we got:** implemented on local branch `fix/orchestrator-recovery`,
merged with the scheduler rewrite on `integration/orchestrator-scheduler-recovery`
(merge `765c8d1`). In the merged engine the clarification context rides
`ExecMode::FirstRun.operator_context`, so the fresh-retry prompt still
carries it alongside the now upstream-only outputs.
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
runs a harness that asks which checkout to use. The test answers the parked
question, appends a later correction and makes the resumed process exit 7.
It checks the fresh retry prompt for both statements. A manual rerun and its
own retry start with a clean brief.

The independent Linux review passed the full Rust and web baselines, including
the Devin activity test. See the [shutdown review](stale-status-after-dead-attempt.md).

## Original report

Deferred after the 2026-11-28 `new-flow` run. Coddy asked which checkout to
use. The operator supplied the Zori path, which appeared in the resumed
attempt. When that attempt exited with code 1, the watchdog started a fresh
session with the original upstream plan. Its prompt omitted the operator's
answer.
