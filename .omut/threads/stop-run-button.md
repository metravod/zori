---
status: done
created: 2026-12-01
updated: 2026-12-01
by: devin/swe-2-high
---
# Stop run/node button (D12 stop half)

## What was done

Operator stop for runs and nodes, end to end:

- `TaskStatus::Stopped` / `RunStatus::Stopped` in `src/state.rs` (kebab-case
  `"stopped"`, terminal, `recompute_status` → `Stopped` when a required node
  was stopped and nothing failed — `Failed` still wins).
- `StopFlag`/`StopSet` in `src/runner/util.rs`: a pollable+awaitable flag,
  and per-attempt set = node flag + run-stop epoch.
- `TrackedRun` stop machinery in `src/runner/run.rs`: `stop_epoch`
  (AtomicU64 bumped by `stop_run`), `stop_nodes` map (per-node flags planted
  by `stop_node`), `admit`/`disarm`, `settle_stopped`. Every drive
  (`run_all`, `rerun`, `steer`, `rerun_stale`, `launch`) captures an epoch;
  a stale epoch or a planted node-stop denies admission and the node settles
  `Stopped` — a stop belongs to the attempt it interrupted, so a later
  rerun admits cleanly.
- `spawn_captured` takes `&StopSet`: a `select!` arm on `stop.fired()` runs
  `kill_group()` (SIGTERM → 1.5 s → SIGKILL, same as timeout) and reports
  `out.stopped`; `exec_once` maps it to `Verdict::Stopped` → status
  `Stopped`, artifacts/meta/manifest kept (`stopped by operator` head on
  err.txt).
- `wait_for_answers` selects on the flag too — a `Waiting` node unparks as
  `Stopped`, questions closed.
- Run-stop in `run_all`: pending nodes settle `Stopped` (epoch check before
  the `blocked()` check — a run-stop is not a dep failure). Single-node
  stop: dependents still settle `Skipped`.
- API: `POST /api/runs/:id/stop` with `{}` (run) or `{ "node": "x" }` in
  `src/ui/control.rs` + router. Node-stop refuses terminal nodes (409).
- Gates: `Stopped` is rerunnable; `Stopped` is steerable only when the node
  has a session handle (D12: steer resumes the same session); steer claim
  restores the true pre-steer status.
- Web: `stopped` in `STATUS` + `.st-stopped` (gray), `stopRun()` in
  store.js, Stop button in `cv-head` (visible while any node is
  pending/running/waiting), per-node stop in card-tools and the NodePanel
  action row.

## Verified

Toolchain appeared mid-session (rustup → cargo 1.100.1):

- `cargo check` clean; `cargo clippy -- -D warnings` clean after one
  `#[allow(clippy::too_many_arguments)]` on `exec_once` (same convention as
  `spawn_captured`). The `tower-http` unused-dep manifest warning is
  pre-existing, untouched.
- `cargo test`: **229 unit + 3 CLI, all green**, including the two new
  tests (`stop_run_kills_in_flight_and_settles_pending_stopped`,
  `stop_node_settles_node_and_skips_dependents`).
- Live e2e on a debug `zori ui` with a `sleep` harness flow: run-stop →
  `a` killed `running→stopped`, `b` `pending→stopped`, run `stopped`;
  node-stop on `a` → `a stopped`, `b skipped`, run `failed` (dep rule).
- `cargo fmt` NOT run: this toolchain's rustfmt wants to reformat large
  parts of the untouched tree (pre-existing drift); matching local style
  was done by hand instead.

## Follow-ups

- The stale-status defect (`threads/stale-status-after-dead-attempt.md`):
  the stop path is exactly the settle semantics shutdown needs — the
  process exit path could fire `stop_run` before dropping, so a dead zori
  leaves `Stopped` runs instead of stale `running` ones.
- `stop` icon already existed in `web/icons.js`; the `.st-stopped` color is
  gray — pick a distinct hue if it reads too close to `waiting`.
