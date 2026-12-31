---
status: done
created: 2026-12-23
updated: 2026-12-30
by: devin/swe-2-1-high
---
# Fault tolerance: failure classes, failover, Skipped repair

Design source: `docs/design/fault-tolerance.md` (D20, accepted; Crew artifact `art-156`). Evidence: all local `zori-runs/*/manifest.json` (79 runs) — 121 failed attempts, 63 provider quota/account, 20 same-pair retries that hit the same quota again, 38 skipped attempts.

## Plan / owners (crew zori-dev-team, chain-153)
- F1 classification + retry policy + v2 handoff brief — @backend
- F2 Skipped repair (auto back to Pending, update-node for skipped, unblock/allow_missing) — @backend
- F3 failover policy (`off|ask|auto`, Waiting + `PendingAction::Failover`, restart) — @backend
- F4 UI spec — @designer; implementation — @frontend
- F5 end-to-end QA incl. a live failover — @qa

## Where we got
F1–F3 are implemented in the uncommitted working tree:

- Failure classes are stable snake_case values (`provider_quota`, `provider_account`, `content_policy`, `config`, `workspace`, `timeout`, `transient`, `crash`, `incomplete`, `stopped`); failure provenance lands in `meta.json`, manifest attempts and `metrics.last_failure`. Same-pair retry is class-aware; deterministic quota/account/content/config/workspace causes do not burn the normal retry budget. `retry_after` is parsed for reset hints.
- Manual and failover continuations use handoff brief v2: stop class/cause, latest attempts, artifact pointers, output/stderr/transcript and read-only Git workspace diffstat evidence. Untracked evidence uses a disposable Git index initialized from the post-dependency tree.
- Skipped consumers can be repaired in place: producer repair returns still-blocked-free skipped nodes to Pending and starts them; Done descendants still become Stale. `update-node` supports atomic skipped-node repair with dependency narrowing; `/api/runs/:id/unblock` and `zori node unblock` write consumer-side `allow_missing`; missing outputs are explicit placeholders and their patches are not inherited.
- Failover config resolves flow-wide with task overrides (`mode`, `to`, `max_handoffs`, `on`). Eligible failures park as Waiting without an execution slot, create `PendingActionKind::Failover`, hold consumers Pending, support approve candidate/retry-same-pair/reject through HTTP+CLI, auto/unattended explicit-candidate mode, timeout/stop/shutdown settlement, flow persistence, handoff accounting without retry-budget consumption, Fleet fallback only in ask, and restart recovery of the open decision.
- Operator docs updated: `docs/supervision.md`, `docs/flows.md`, `docs/console.md`, `docs/cli.md`, `skills/zori-config.md`.

Verification on final diff with `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/backend-ft-check`: `cargo fmt --check` green; `cargo clippy --locked --all-targets -- -D warnings` green (only pre-existing `tower-http` manifest warning); `cargo test --locked` **689 lib passed + 1 ignored, 8 ACP passed + 1 ignored live probe, 23 CLI passed**; all `web/*.test.mjs` **21/21** green; `git diff --check` green.

F4 desktop and phone UI is implemented in the same uncommitted working tree per [ADR §6](../../docs/design/fault-tolerance.md#6-ui-спек--designer-реализация--frontend):

- New `web/failover.js` (registered in `src/ui/router.rs`) plus integration across `web/store.js`, `web/graph.js`, `web/desktop.js`, `web/node-transcript.js`, `web/canvas.js`, `web/app.js`, `web/panels.js`, `web/phone.js`, and `web/styles.css`.
- Dedicated lavender `Waiting for failover` status and `Choose how to continue` decision card in NodePanel (replacing composer while keeping `Stop` in header) and Inbox (`Failover · {node}` + `Open node`), visually distinct from amber `ASK` and red `Failed`.
- Full §6.2–§6.4 contract: 10 failure class labels + legacy stderr fallback, `Attempts`/`Handoffs`, local timezone reset/expiry timestamps (`ask_timeout_secs === 0` hidden), first-slash candidate splitting for multi-slash model IDs, searchable Fleet Picker dialog/sheet with focus restoration, conditional `Retry same pair` (`same_pair_retry === true`), `Leave failed…` confirmation dialog, shared `(runId, actionId)` in-flight lock (`Applying decision…`), compact-SSE authority (ignoring legacy HTTP `state`), 409/400/5xx `/actions` reconciliation, and transitive `Waiting for failover on {producer}` consumer labels respecting `allow_missing` and `Done`.
- §6.5 terminal & draft controls: `Failed` › Settings `Continue on another pair…`, `Skipped` › Settings blocker diagnosis + `Run without {dep}…` (`POST /unblock`) + atomic brief/dependency narrowing (`POST /update-node`), and Draft flow-level failover policy editor (desktop `Run configuration › Failover` and phone `Failover policy` sheet) preserving candidate order, `max_handoffs = 0`, and task overrides.

F4 verification: `web/*.test.mjs` **91/91** (22 files incl. `web/failover.test.mjs`), Chromium E2E `web/failover.e2e.mjs` + `node-transcript.e2e.mjs` + `dialogue-phone.e2e.mjs` + `dialogue-desktop.e2e.mjs` green, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked --lib ui::` (**113/113**) in `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/frontend-f4-check`, `git diff --check` green, and desktop/phone screenshots visually verified.

F5 QA returned **PASS** (`art-181`) with no landing blockers. The three backend follow-ups from that report are now closed and accepted by @qa (`art-186`, `art-194`): failover-parked nodes reject operator answer/steer input until the failover action is resolved; failover approve re-checks `max_handoffs` before committing a stale or re-injected decision; `/unblock` maps typed validation errors and writes run-owned `flow.yml` before applying the in-memory repair, so persistence failure returns 500 without mutation.

The two Medium UI follow-ups from `art-181` (`msg-192`) are now closed by @frontend in the same uncommitted tree:
- `decideFailover` (`web/store.js`) now includes `403` in `maybeResolved`, reconciling `GET /api/runs/:id/actions` before re-enabling buttons (or marking `Decision already resolved` if already closed).
- `eligibleFleetPairs` (`web/failover.js`) now fails closed (`pairs: []`, `loadingCatalog: true`, `Loading harness catalog…`) while `S.harnesses` is empty so non-agent harnesses cannot appear in Fleet Picker or policy candidate add before capabilities load.
- Bonus §6.4 E2E & focus hardening: failover modal dialogs mount `useSheetFocus` only while open (`FleetPairPickerDialog`, `LeaveFailedDialog`, `UnblockConfirmDialog`) and `useSheetFocus` Tab trap (`web/node-transcript.js`) includes form inputs; `web/failover.e2e.mjs` now verifies initial search-input focus, desktop `Tab+Enter` selection, `Escape` focus return, re-failover with a new action id/updated counters, `failover-timeout` (`Failover decision expired`), and `stop` (`Stopped` + `Skipped`).
- Gates green: `web/*.test.mjs` **91/91**, Chromium E2E `failover`/`node-transcript`/`dialogue-phone`/`dialogue-desktop`, `git diff --check`.

## Landed

@qa final re-verify returned **GO** (`art-199`). @release landed the complete QA-approved F1–F4 + hardening scope on `main` as `6f13b85` (`Add failure-aware failover and skipped-node repair`), including ADR D20, operator docs, backend/CLI/UI implementation and regression coverage. Verification by @release on isolated `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/release-v083`: `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (only the pre-existing `tower-http` manifest warning); `cargo test --locked` **691 lib passed + 1 ignored, 8 ACP passed + 1 ignored live probe, 23 CLI passed**; `cargo build --locked`; `web/*.test.mjs` **91/91**; Chromium E2E `failover`/`node-transcript`/`dialogue-phone`/`dialogue-desktop` all passed; debug-binary `examples/smoke-echo.yml` **5/5**; `git diff --check` clean. Main CI `51407649968` is green.

## Released

Shipped as **v0.8.4** (`4a702f3`, tag `v0.8.4`, hand-written notes `docs/release-notes/v0.8.4.md`). Main CI `51430932598` green; Release `51430936288` green across all four native targets plus publish. The first release attempt lost both macOS jobs to GitHub runner acquisition after 15 minutes with zero executed steps; rerunning only the failed jobs acquired runners and preserved the successful Linux evidence. GitHub Release `v0.8.4` is non-draft/non-prerelease with four archives and `SHA256SUMS`, and its body exactly matches the hand-written note. Linux x86_64 archive checksum matches (`d7c62a7ae2587d7430bff5113143afdfd9f360b608a598eb415b7183e3acce0b`), the extracted binary reports `zori 0.8.4`, and `examples/smoke-echo.yml` passed 5/5. Homebrew tap update `51438310113` committed `Formula/zori.rb` (`381d05a`) with all four v0.8.4 URLs/digests matching `SHA256SUMS`; `/srv/dev/homebrew-tap` fast-forwarded. Host binary reports `zori 0.8.3` and `zori update --check` sees v0.8.4; updating/restarting the console service remains external to the child session.

## Follow-up release v0.8.9

The provider-reset-hint visibility follow-up shipped as **v0.8.9** (`7d4db5c` feature, `c4e867c` release, tag `v0.8.9`): a process-local exact `(harness, model)` reset registry is fed from classified `FailureInfo.retry_after` at both runner failure sites; compact run frames publish `rate_limited_until`; pipeline and Crew cards show an hourglass countdown chip with reset-time tooltip and hide it at expiry. This is an operator hint only — retry/failover scheduling policy is unchanged. Release `52850734671` passed all four native targets plus publish on the first attempt; the published body exactly matches `docs/release-notes/v0.8.9.md`, all four asset digests match `SHA256SUMS`, linux x86_64 checksum `39f33c6188f8c2cd77a39d1ed8328072b5787833b5af375e7e1b81751a1edb50` matched, extracted `zori 0.8.9` passed echo smoke 5/5, and tap update `52854888292` wrote formula commit `5638faf` with matching digests. Host binary reports `zori 0.8.8` and `zori update --check` sees v0.8.9; service update/restart remains external.

## Follow-up release v0.8.10

The operator retry/failover follow-up shipped as **v0.8.10** (`c3f4f61` feature, `09bb5e2` release, tag `v0.8.10`): failed Crew invocations can be retried from Team Chat or `POST /api/runs/:id/crew/invocations/:inv_id/retry` while preserving trigger message, chain, hop and ask linkage; the retried invocation gets a fresh session at the queue head, optional validated harness/model failover is persisted through the run-owned `flow.yml`, duplicate/in-flight conflicts are explicit, and watchdog now parses compact provider reset durations such as `36h30m38s` into `retry_after` (the real Antigravity quota format). Release `52951286161` passed all four native targets plus publish on the first attempt; the published body exactly matches `docs/release-notes/v0.8.10.md`, all four asset digests match `SHA256SUMS`, linux x86_64 checksum `def2018fac5a9f7357f25c1a4908226d88957cbee3e67ee54da0740c5bf106a4` matched, extracted `zori 0.8.10` passed echo smoke 5/5, and tap update `52954706405` wrote formula commit `e3c9d5f` with matching digests. Host binary reports `zori 0.8.9` and `zori update --check` sees v0.8.10; service update/restart remains external.

## Deferred follow-ups (non-blocking)

- Low UI cosmetics: hardcoded reject-reason text and node id in the NodePanel failover card header.
- Operator may still override ADR §9 defaults.
- Out of scope for this implementation: automatic retry-after-reset scheduling, Crew member auto-failover, Fleet pair health score.

## Next step

None for this implementation; released in v0.8.4.
