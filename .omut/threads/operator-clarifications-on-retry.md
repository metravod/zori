---
status: open
updated: 2026-11-28
by: codex/GPT-6
---
# Preserve operator clarifications across fresh retries

Deferred after the 2026-11-28 `new-flow` run. Coddy asked which checkout to use. The operator supplied the Zori path, which appeared in the resumed attempt. When that attempt exited with code 1, the watchdog started a fresh session with the original upstream plan. Its prompt omitted the operator’s answer.

When revisiting this, include answered questions and relevant clarifications in fresh retry prompts, linked to the task they address. Verify with an upstream plan that conflicts with the operator’s later correction. After a fresh retry the executor should see the correction and follow it. Project directory selection is tracked separately.
