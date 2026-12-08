---
status: done
updated: 2026-12-08
by: agy/gemini-4-neon-medium
---
# Stale node status after a dead attempt

**Where we got:** fixed and shipped in **v0.4.7** (`integration/orchestrator-scheduler-recovery`, merge `765c8d1` + spawn-gate fix `0447f36`). `zori ui` owns SIGINT/SIGTERM/SIGHUP shutdown: closes SSE streams, stops every managed `TrackedRun` via the process-group path, blocks new admissions, waits bounded time for workers to settle, and flushes `state.json` before exiting with conventional signal status (130/143/129).

**Semantics:**
- Shutdown-killed children settle `Stopped` (`interrupted by zori shutdown`), do not count as failed attempts, and do not spend retry budget or spawn `r1`. Denied pending nodes settle `Stopped`; operator stops stay `stopped by operator`.
- Reload converts persisted non-terminal `Running`/`Waiting`/`Pending` nodes to rerunnable `Stale`, closes open attempt spans/questions, records recovery cause, and avoids marking zombie runs `Completed`.
- Console locks the run directory, writes an initial snapshot before spawning workers, validates backup run IDs, and scopes retry turns to their own watchdog drive.

**Verification:** `tests/cli.rs::ui_sigterm_mid_attempt_settles_then_reloads`, unit regressions for shutdown-vs-operator accounting and zombie reload, independent review covering SIGTERM/SIGHUP/SIGKILL reload + rerun, plus full CI (263 lib + 5 CLI + 93 web checks).

**Remaining risk:** SIGKILL cannot run user-space shutdown (mitigated by reload recovery); a worker stuck beyond the 25 s shutdown window is forced to `Stopped` with best-effort process-group cleanup.

**Incident history:** observed 2026-11-23 (`swe-review`), reproduced 2026-11-25 (`chat-1795606541013`, `chat-1795607693383` on Ctrl+C), and 2026-12-01 (`harnesses-2dclaude-2dpi-2dqwen-1796106974095`).
