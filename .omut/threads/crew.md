---
status: active
created: 2026-12-22
updated: 2026-12-30
by: devin/swe-2-1-high
---
# Zori Crew (standing teams with Team Chat)

Source of truth: `docs/design/crew.md` (ADR). Run B built the MVP in four
stages (`core-exec`, `crew-backend`, `crew-ui`, `integrate`); this thread
records the polish stage that closed the independent review of the integrated
patch.

## What the MVP is

- `mode: crew` flows (`src/config.rs`, `src/crew/model.rs`): named members, one
  shared `cwd`, no DAG wiring; old `flow.yml`/`state.json` load unchanged.
- `src/crew/scheduler.rs` (`CrewCoordinator`): per-member FIFO queues, Crew
  default `max_parallel = 2`, per-cwd `RwLock` with `read_only`, structured
  `ask`/`handoff`/`reply` routing through `zori crew` (author and invocation
  come from the scoped token, message text is never parsed), hops/depth/queue
  budgets, ask-cycle detection, fan-out barriers, pause/stop, restart recovery
  with auto-pause.
- `src/runner/core.rs` (`ExecutionCore`): the shared turn engine extracted from
  `exec_once`; Pipeline keeps its behaviour, Crew reuses it with
  `CrewKeepHistory` reset policy, `output.md`, `changes.diff`.
- HTTP: `/api/crews`, `/api/runs/:id/crew/*` (`src/ui/crew.rs`); CLI:
  `zori crew say|publish|members|history|artifacts|artifact|send|pause|resume|stop`.
- UI: `web/crew.js` — New Crew, Team Chat with `@` addressing, Details per
  attempt, Stop / Stop chain / Stop all, Pause/Resume; phone layout with
  Chat / Team / Files tabs.
- Retention GC never touches Crew runs (decision 4).

## Operator decisions (ADR §11.2) as implemented

1. Restart with unfinished chains/queues → crew auto-paused with a system
   notice; idle crews are not paused.
2. A member in `WaitingReply` only runs its own `AskResume`; other traffic
   waits in the queue.
3. Explicit `Task.read_only`; `permission_mode == plan` is only the fallback
   for harnesses that have `permission_modes`.
4. Crew runs are exempt from retention GC; archive/delete is future work.
5. `output.md` is always written; the chat chip appears only when the summary
   was cut (`CHAT_SUMMARY_MAX_CHARS = 1500`, counted in chars).
6. Crew default `max_parallel = 2`.
7. Fan-out `--ask` to N targets costs N hops and reserves exactly one slot for
   the combined ask-resume.

## Review findings closed at polish

- H1 empty-prompt gate: `plan()` rejects a Pipeline task with empty `in` and no
  `depends_on` (the UI validator already did), so `zori run` no longer starts
  with an empty prompt.
- H2 panicking worker: `MemberGuard` releases the member slot on unwind and the
  dispatcher catches the panic, failing the invocation instead of wedging it.
- H3 `## Team updates` on native resume: implemented — the roster delta since
  the member's previous turn is fixed at claim time (`CrewInvocation.team_updates`).
- M1 publish TOCTOU: names are reserved with `link(2)`, never check-then-rename.
- M2 `fresh_workspace` guard restored in `ExecutionCore.prepare_workspace` error path.
- M3 an exhausted chain rejects further `ask`/`handoff` without re-posting the notice.
- M4 restart notice dedups against the last chat message only.
- M5 removing a member plants a stop flag (covers the status-check/commit window).
- M6 ADR text aligned to the decided 1500-char threshold.
- L1 legacy Pipeline `state.json` with attempt slices: direct fixture.
- L2 crew diff snapshots run git with `core.hooksPath=/dev/null`, `core.fsmonitor=false`.
- L3 `changes.diff` capped at 4 MiB (cut at a line boundary; `diffstat.json` keeps the true size).
- L5 new files are marked intent-to-add in the patch worktree so a plain `git diff` carries them.
- L6 (no explicit `DefaultBodyLimit` on crew JSON routes) left as is: axum's 2 MiB default plus the 16 KiB message / 10 MiB artifact checks cover the MVP.
- Found while running gates: `web/dialogue-desktop.e2e.mjs` failed deterministically on the patched tree (Escape pressed before the sheet's key handler is installed) and flaked on base too under headless load; the suite now waits for focus/effects instead of fixed sleeps.

## Verification (final run, isolated target dir)

- `cargo fmt --check` clean; `cargo clippy --locked --all-targets -- -D warnings` clean (only the pre-existing `tower-http` manifest warning); `cargo test --locked`: 626 lib + 8 acp + 23 cli = 657 passed, 0 failed.
- `node --test web/*.test.mjs`: 21 suites, 81/81.
- Playwright: `crew.e2e.mjs` (all MVP checks), `dialogue-desktop`, `dialogue-phone`, `node-transcript`, `settings` — exit 0, two consecutive rounds.
- `git diff --check` clean.

## Release v0.8.0 (prepared 2026-12-22)

- Version 0.8.0 in `Cargo.toml`/`Cargo.lock`; release note `docs/release-notes/v0.8.0.md`.
- `release.yml` publishes `docs/release-notes/<tag>.md` as the release body when the file exists.
- Committed to `main` and tagged `v0.8.0` (single commit, author `zori/opencode`).
- Release run `50963823525`: green on x86_64/aarch64 Linux and macOS after one rerun — the first attempt failed only on `macos-15-intel` in `ui_tests::run_proposal_validates_and_boots_the_edited_flow_end_to_end` (6 s `wait_node_status` timeout on a slow runner; the test is untouched by this patch). Worth raising that timeout or moving the test off wall-clock.
- Push CI `50963819881` green; linux x86_64 archive checksum matches `SHA256SUMS`, binary reports `zori 0.8.0`; tap update `50967378685` regenerated the formula.
- The release body first came out auto-generated: the `publish` job had no checkout, so `docs/release-notes/<tag>.md` was never found. Fixed in the follow-up commit (checkout + `$GITHUB_WORKSPACE` path); v0.8.0's body was edited by hand to the written note. First release that exercises the fix: the next one.

## Follow-up release v0.8.2

- Per-member isolated Git worktrees, trunk integration, automatic conflict
  recovery, upstream sync and explicit landing shipped in v0.8.2; see
  [crew-worktrees](crew-worktrees.md) and ADR `docs/design/crew-worktrees.md`.
- The Polaris ASK dialogue rework also shipped in v0.8.2; see
  [ask-dialogue](ask-dialogue.md).

## Follow-up release v0.8.3

- Animated communication lines between member cards shipped as temporary Crew message links with Team Chat history preview; see [crew-message-links](crew-message-links.md).

## Open / unfinished

- `zori update`/restart of the console service onto v0.8.3 was not run (the task rules keep the live child-session console untouched); the installed host binary reports `zori 0.8.2` while `zori update --check` sees v0.8.3.
- Physical iOS/Android check of the Crew phone layout (only headless Chromium at 390×844 was run).
- The Crew flow example has no file under `examples/`; the guide documents the YAML inline.
- `dialogue-desktop.e2e.mjs` is still sensitive to headless frame timing in this environment (7–8 of 8 runs before the final hardening; 2/2 full rounds after); worth a follow-up to drive sheets through their focus contract everywhere.
- Machine note for the next run: `/tmp/pwvenv` and the unpacked Chromium libs were gone; Playwright from `/tmp/zori-pw`, node from `/tmp/node-v22.12.0-linux-x64`, libs unpacked from `.omut/local/e2e/debs` to `/srv/dev/tmp-cargo/polish-chromelibs` (root filesystem is 97% full — keep cargo targets on `/srv/dev`).

## Post-MVP (ADR §11.3)

- Automatic recipient routing without `@mention`/selection (router/triage model).
- UI graph of the actual execution chain (data is already stored in `CrewInvocation`).
- Converting a Crew chain into a saved Pipeline (`flow.yml`).
- Archiving/deleting a Crew from the UI and rotating `crew.messages` into a JSONL journal.
- Voice input / push notifications on mobile.

**Next step:** update/restart the console host onto v0.8.9 outside the child session, then observe the first real default-worktree Crew and run the physical-device/docs-only pilots listed above.
