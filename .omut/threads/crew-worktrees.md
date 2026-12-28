---
status: active
created: 2026-12-22
updated: 2026-12-25
by: devin/swe-2-1-high
---
# Crew: isolated per-member worktrees and patch exchange

Design source: `docs/design/crew-worktrees.md` (D19, accepted). Grounded in the only
real Crew run on this host, `zori-runs/zori-2ddev-2dteam-1797914814232`.

## Evidence from the real run
- frontend inv-3 `changes.diff` (art-8) = 855 KB / 69 files, all from its own
  `git merge origin/main` fast-forward (reflog `HEAD@{1797915394}`); it was passed
  to designer as an input artifact. Shared-mode bug, fixed by ADR §6 (P0).
- `.omut/brief.md` and `.omut/log.md` changed in 4/4 write turns; parallel top
  inserts into `log.md` conflict, `merge=union` via `-c core.attributesFile` merges
  them cleanly (checked on the real lines, git 2.34).
- release inv-18 held the shared write lock for 1887 s and committed/tagged/pushed
  from the operator's checkout.
- No real parallelism happened; product files never overlapped.

## Decided (2026-12-22)
Operator accepted all six recommendations of ADR §12; D19 is accepted.

## Progress
- 2026-12-25 · devin/swe-2-1-high · The first real default-worktree Crew creation exposed a relative-runs-root P0: the console default `zori-runs` is relative, while `git worktree add` resolved `<run>/worktrees/.trunk` against the project repository cwd, so three attempts created nested `<repo>/zori-runs/...` trunks and failed verification with `has no .git entry`. Fixed by absolutizing the run dir in `CrewTrunk::ensure` and `remove_member_checkout`; regression coverage exercises trunk creation, member preparation and member removal with a genuinely relative run dir. Gates green: fmt, clippy `-D warnings`, 704 lib tests + 1 ignored, 19/19 Crew-worktree tests, and a patched-binary end-to-end `POST /api/crews` from a console started with relative `zori-runs` (correct `.trunk` + member worktree, no nested path in the project repo). The three erroneous worktrees/branches, empty failed run dirs and verification refs were removed with operator approval. main and annotated tag `v0.8.6` were pushed; release workflow `51782396901` was queued at tag push. Artifact verification, tap update and console deploy/restart remain open.
- 2026-12-22 · @backend implemented P0 in the shared checkout as an uncommitted diff:
  `pre_head`/`pre_refs` capture, own-vs-imported commit classification, ADR §6
  3-way attribution baseline through `git read-tree -m -i` in a disposable index,
  `upstream.json` evidence for every import, fallback without `changes.diff` plus
  `includes_upstream: true` when the attribution merge cannot be materialized,
  and a short `[pulled N upstream commit(s) base..tip]` marker on Crew result
  messages. Empty/imported diffs are not registered as colleague input artifacts;
  `upstream.json` is inspectable in run details as metadata. Real-git regressions:
  pure FF import, FF+one own edit in a pre-dirty tree, own merge commit,
  attribution conflict, ordinary own commit. Gates green in isolated
  `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/backend-p0-target`: fmt, clippy
  (`tower-http` manifest warning only), `cargo test --locked` 631+8+23.
- 2026-12-22 · @backend implemented P1 in the same uncommitted checkout:
  opt-in `crew.workspace: worktree`, persistent `<run>/worktrees/<member>`
  checkouts on `zori/<run>/<member>`, Zori-owned `<run>/worktrees/.trunk` on
  `zori/<run>/crew`, sticky trunk target state, pre-turn sync with
  repo-relative cwd preservation, post-turn `zori/<member>` commits,
  serialized trunk integration, union-merge attributes, `link_ignored`
  symlinks hidden from capture, member-conflict pause/operator-resolution
  flow, crash recovery, squash/merge operator land through HTTP+CLI, and
  workspace rules/contributors in prompts plus `skills/zori-crew.md`.
  Integration mutex is taken only after `drop(cwd_guard)` per ADR §8;
  worktree-add/first trunk initialization uses a separate small lock.
  Regressions cover parallel distinct-file integration, conflicts and
  resolution, union `.omut/log.md`, ignored symlinks (including special
  characters), wrong-branch recovery, dirty-target land refusal, CAS target
  update, sticky target, member removal archive, foreign trunk branch,
  member-cwd stability, and shared-mode compatibility. Gates green in
  isolated `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/backend-p1-check`: fmt,
  clippy (`tower-http` manifest warning only), `cargo test --locked`
  649+8+23; detailed report in Crew artifact `art-69`.
- 2026-12-22 · @backend implemented P2 in the same uncommitted checkout:
  `InvocationTrigger::IntegrationFix`, persistent per-member integration
  blockers, conflict-preserving fix preparation, textual conflict-marker
  rejection, one-hop-per-fix accounting and `fix_attempts` escalation. Member
  queues hold autonomous traffic behind the fix while explicit user messages
  remain the operator recovery path. Conflicted asks are retargeted to the fix
  and are answered only after integration; if automatic fixing escalates, the
  first successful operator-recovery integration adopts the orphaned ask.
  Participant `zori crew land` is authorized by the new `crew-land` scope plus
  `crew.land.members`, checkpoints the active turn as `zori/<member>`, then
  integrates and lands under the Crew mutex. Advanced land targets are merged
  into trunk before user chains, with conflict abort/system notice and
  `upstream_synced_at`. Guide and `zori-crew` skill updated. Regressions cover
  fix success/retry/exhaustion, ask retargeting/operator recovery, upstream
  sync/conflict, participant checkpoint land authorization and HTTP/token
  denial. Gates green in isolated `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/backend-p2-check`:
  fmt, clippy (`tower-http` manifest warning only), `cargo test --locked`
  656 lib passed + 1 ignored, 8 ACP passed + 1 ignored live probe, 23 CLI
  passed, `git diff --check`; detailed report in Crew artifact `art-76`.
- 2026-12-22 · @backend implemented P3 in the same uncommitted checkout:
  integration chips (`integrated`/`conflict`/`error`/`discarded`), member
  branch+ahead/behind display, Workspace/Trunk dialog with structured trunk
  diffstat, member divergence, conflict retry/discard actions, squash/merge
  land form, workspace migration controls, and an explicit auto/workspace
  selector in New Crew. New HTTP-created Crews in a git checkout now default
  to `worktree` when the operator did not choose a mode; non-git cwd stays
  shared and explicit choices are preserved. Backend endpoints cover
  workspace/trunk status, operator-forced conflict retry, discard+archive
  with queued-fix cancellation/orphaned-ask failure, idle-only migration,
  unlanded-trunk protection and flow.yml persistence. Regressions cover
  retry/discard state transitions and error codes, migration both directions,
  HTTP default resolution, agent-token denial, CLI worktree-mode artifact
  flow, and a real-browser fan-out conflict → automatic fix → chip/branch /
  diffstat → UI land scenario. Gates green in isolated
  `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/backend-p3-check`: fmt, clippy
  (`tower-http` manifest warning only), `cargo test --locked` 660 lib passed
  + 1 ignored, 8 ACP passed + 1 ignored live probe, 23 CLI passed, all 21
  `web/*.test.mjs` files (`crew.test` 14/14), real-server `crew.e2e.mjs`,
  `git diff --check`; detailed report in Crew artifact `art-83`.

- 2026-12-22 · @backend closed the QA follow-ups from `art-89` in the same
  uncommitted checkout. Regression coverage now pins `crew_not_idle`,
  running-fix discard `integration_fix_running`, the atomic queued-fix
  cancellation helper, non-git `not_a_git_repo`, migration flow.yml
  persistence, and restart reconciliation (durable mode wins, sessions are
  cleared). Migration persistence is flow-first and keeps the admission lock
  through the in-memory override commit point. GET trunk/workspace gained
  handler-level operator checks; workspace probe failures classify as
  `workspace_status_unavailable`; retry/error-blocker UI wording and the
  guide's error-code inventory were corrected. Final gates: fmt, clippy
  (`tower-http` manifest warning only), `cargo test --locked` 662 lib passed
  + 1 ignored, 8 ACP passed + 1 ignored live probe, 23 CLI passed, all 21
  `web/*.test.mjs` files, real-server/browser `crew.e2e.mjs` on the final
  embedded binary, and `git diff --check`; detailed report in Crew artifact
  `art-93`.

- 2026-12-22 · @release integrated the complete P0–P3 diff together with the
  ASK dialogue work for the v0.8.2 release candidate, updated the README/guide,
  crew skill, version and hand-written release notes. Because the operator
  explicitly asked for both backend and frontend work in one release, the QA
  hunk-split boundaries were no longer needed. Release gates are green; publication
  verification is in progress.

- 2026-12-22 · @release published and verified v0.8.2: CI `51071250679` and
  Release `51071254396` green on all four native targets plus publish; the
  hand-written release body was used, all four archives and SHA256SUMS were
  uploaded, linux x86_64 checksum matched, the extracted binary reported
  `zori 0.8.2` and passed smoke echo 5/5, and tap update `51075154517` wrote
  formula commit `80e0586` with matching digests. Console host update/restart
  remains outside the child session.

- 2026-12-28 · @release closed the v0.8.6 publication evidence gap while preparing
  v0.8.7: Release `51782396901` had published all four archives + SHA256SUMS, the
  body exactly matched the hand-written note, linux x86_64 checksum
  `2f01066e2259e3158db5718ad38f9ef43a97a66c4f0caf3e683711cd9f6db756` matched,
  the extracted binary (`9698bccd97d39ffaef6fc52e294c2d560206418902492a6c23a8ccdc3cf2d801`)
  reported `zori 0.8.6` and passed smoke echo 5/5, and scheduled tap update
  `51797100143` wrote formula commit `fd42fac` with all four digests matching.

- 2026-12-28 · @release shipped v0.8.7 with the Crew card workspace-chip fix:
  feature `ad63586`, release commit `ba2e589`, tag `v0.8.7`. Member cards no longer
  render raw generated branch/worktree-like text as a full row; they show a compact
  `.crew-ws` chip in the header (`⎇ +A −B`, `⎇`, or `⎇ !`) with details in the
  tooltip. Local gates: fmt, final-tree clippy, final-tree `cargo test --locked`
  704 lib + 1 ignored / 8 ACP + 1 ignored / 23 CLI, final debug build `zori 0.8.7`,
  web units 94/94, real-server Chromium `crew.e2e.mjs` against embedded assets,
  smoke echo 5/5. CI `52235972063`, Release `52235994897` (four native targets +
  publish) and tap update `52239006092` are green; linux x86_64 checksum
  `b34602b574e9db723ce2d7bf6769bda2e00d1fae263f7598e54080fe9d5be322` matched,
  extracted binary `25cbdda62cda34f687aa7a14fcaf743799f6e997aa9ec0c8204f0d208f219393`
  passed smoke echo 5/5, formula commit `339ec23` matches all four digests.

**Next step:** Observe the first real default-worktree Crew after the console is
updated/restarted onto v0.8.7; no code work is open in this thread.
