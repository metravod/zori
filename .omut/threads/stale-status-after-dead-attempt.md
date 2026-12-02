---
status: done
updated: 2026-12-02
by: devin/SWE-2.1
---
# Stale node status after a dead attempt

**Where we got:** implemented on local branch `fix/orchestrator-recovery`,
merged with the scheduler rewrite on `integration/orchestrator-scheduler-recovery`
(merge `765c8d1`). The integration added a spawn-gate regression
(`0447f36`) and kept the shutdown reason honest at the pre-spawn stop check.
`zori ui` now owns SIGINT/SIGTERM/SIGHUP shutdown instead of the runner's
legacy process-exiting death handler. Shutdown closes SSE streams, interrupts
every managed `TrackedRun` through the existing stop/process-group path, blocks
new admissions, waits bounded time for workers to settle, and flushes the final
snapshot to `state.json` before exiting with the conventional signal status
(130/143/129).

**Semantics:** a shutdown-killed child settles `Stopped` with the cause
`interrupted by zori shutdown`; it is not a failed attempt and does not consume
watchdog retry budget or spawn `r1`. Pending nodes denied admission for the same
reason settle `Stopped` rather than `Skipped`. Operator stops still say
`stopped by operator`. Reload converts persisted non-terminal
`Running`/`Waiting`/`Pending` nodes to rerunnable `Stale`, closes open attempt
spans/questions, records the recovery cause, and prevents the run from looking
successfully `Completed` merely because every zombie was converted to a terminal
state.

**Regression coverage:** `tests/cli.rs::ui_sigterm_mid_attempt_settles_then_reloads`
boots a real console and sleeper child, sends SIGTERM mid-attempt, checks exit
143, the killed process group, one stopped manifest attempt with no retry, the
persisted terminal state, and the same honest state after a restart/reload.
Runner and reload unit regressions cover shutdown-vs-operator accounting and
zombie `Running`/`Waiting`/`Pending` recovery.

The independent review exercised SIGTERM while reading the initial flow and
SIGHUP during a terminal run. A real SIGKILL fixture reloaded with a closed
attempt span and a stale node, then completed through the console rerun API.
The fixture explicitly released the surviving child after killing its supervisor.
Other regressions cover a blocked stdin write hiding a genuine exit code and a
helper surviving into a fresh retry after an explicit harness protocol failure.

A console now locks the run directory, writes an initial snapshot before
launching a worker, and rejects a backup whose stored run ID belongs to a
different directory. Fresh retries retain only operator turns from their own
watchdog drive.

Linux verification passed formatting, Clippy, 263 library tests, five CLI tests
and all 93 web checks. The web suites used Qwen Code's bundled Node v22.23.5.

**Remaining risk:** SIGKILL cannot run user-space shutdown or kill the child
group; reload recovery is the mitigation. A pathological worker that does not
settle within the bounded 25-second shutdown window is forced to `Stopped`, but
its process-group cleanup is still best-effort within the existing capture
architecture.

## Incident history

Seen 2026-11-23 on a `swe-review` console run (devin harness): the node's
restart attempt died in ~2s (fixed separately — relative `--prompt-file`
path), retries were exhausted, yet `state.json` still showed the node
non-terminal.

What the code said before the fix: every attempt end wrote a terminal status
and the persister broadcast each snapshot to `state.json`, and both `run_level`
and the steer/rerun paths settled driver errors as `Failed`. So an in-process
finish could not leave a zombie `Running`; the missing case was the supervisor
itself disappearing.

Reproduced 2026-11-25, twice (`chat-1795606541013`, `chat-1795607693383`):
Ctrl+C on `zori ui` mid-attempt killed the Devin child, the watchdog read it
as "no exit status", recorded the failure and started a restart
(`r1/prompt.txt` written, the new child briefly orphaned to PID 1) before the
server exited. `state.json` stayed `running` with the restart turn as the last
entry.

Third occurrence 2026-12-01 (`harnesses-2dclaude-2dpi-2dqwen-1796106974095`):
the zori process exited ~4 min into the `drop-zcode` devin attempt; the ACP
child logged "Canceling stop token" + `session/prompt` Internal error at
shutdown, and `state.json` was stuck `running` with zero terminal nodes. No
retry was even attempted that time (single `r0/` dir, no `out.txt`/`err.txt`
ever written) — the shutdown path never reached the watchdog's failure
accounting.
