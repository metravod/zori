---
status: active
updated: 2026-12-19
by: agy/gemini-4-neon-medium
---
# Node-level pipeline operations

**Goal:** the operator's model — stop the whole run or any node, change
configs and restart, or add instructions in the node chat and let the same
session continue; after a task finishes, supplement it or change and re-run
with downstream cleanup; optional per-node human approval gate.

**Where we got 2026-12-18:** stop/session retention already existed; this
round implemented and verified the runtime-control slice:
- rerun/repair correctness: a strict consumer that was `Skipped` after a
  producer failure becomes `Stale` when that producer is repaired, so
  `rerun-stale` can refresh it; crash-recovered `Stale` on an optional node
  no longer hard-stops the whole run; `failed` nodes with a resumable
  session can be steered like `done`/`stopped` nodes.
- `POST /api/runs/:id/rerun` now accepts `mode: "continue"`. Continue uses
  the corrected harness/model in a fresh session but deliberately preserves
  the node workspace and carries an explicit handoff brief (old/new pair,
  prior output/stderr, recent transcript, session handle, task/attempt
  artifact paths). Watchdog retries stay in Handoff mode even after a
  nudge/resume and carry the immediately failed continuation's evidence;
  they no longer degenerate into a workspace-resetting first run.
- Handoff evidence is captured in the same admission transaction as the
  continuation claim, so a concurrently finishing steer cannot leave the
  continuation packaging pre-steer output. A continuation task edit that
  changes `cwd` or `workspace` is rejected before claiming: continuation is
  workspace-preserving by definition, while restart is the relocation mode.
- `POST /api/runs/:id/update-node` atomically edits a node only while it is
  `pending` under the scheduler admission lock. Topology, id and
  spawn/review/iteration provenance stay immutable; leaf configuration
  (harness/model, `in`, `out`, cwd/workspace, timeout, args/env,
  permission, watchdog, skills, optional) can be corrected. Validation
  covers harness/model support, step edges, Derby checks and unresolved
  `${inputs.*}` against runtime boot overrides. External source YAML is
  never rewritten; effective graphs persist atomically to `<run>/flow.yml`.
- Persistence of task edits is serialized with admission and avoids the
  external-flow re-entrant mutex deadlock. Dependency validation now keeps
  the explicit `depends_on` list exactly immutable (its order affects patch
  application), rejects newly introduced cross-node data references, and
  recognizes all runner-supported step forms (`.output`, `.dir`, legacy
  bare); prompt feeding uses the same parser so a bare/`.dir` reference is
  not duplicated as an edge-fed section.
- Console: the Brief has “Apply before start” for pending nodes and
  restart/continue-with-changes actions for terminal nodes; model menus now
  offer restart or continue on another Fleet pair and refresh the effective
  flow after edits.
- Rebase integration with the v0.7.4 compact browser stream: pending
  execution-config edits and recovery-flow repointing are urgent semantic
  revisions, so compact publication and state persistence do not lag behind
  the scheduler; continue reruns invalidate lazy detail cursors through
  `detail_epoch`/`detail_version`, while pending config edits deliberately
  leave payload cursors unchanged; legacy full-state control
  acknowledgements no longer overwrite the browser's compact projection —
  the compact SSE frame remains authoritative.
- Docs updated in `docs/guide.md`.

**Verified 2026-12-18 after the v0.7.4 rebase:** `cargo fmt --check`;
`cargo clippy --locked --all-targets -- -D warnings` (the pre-existing
`tower-http` manifest warning still prints but the gate exits green);
`cargo test --locked` green — 472 lib passed (the one-minute compact-stream
benchmark remains ignored), 8/9 ACP (`live_devin_acp_two_turn_probe`
ignored), 17 CLI; all 12 `web/*.test.mjs` suites green (`auth: 21`,
`store: 172`, `graph: 45`, `md: 50`, `node-transcript: 46`, `phone: 57`,
`settings: 34`, `version: 35`, compare TAP 6/6, derby TAP 16/16, planner
TAP 5/5, husky suite green); `node --check` over all `web/*.js` using the
host's embedded Node v22.23.5; `git diff --check`. The external-flow
persistence regression initially exposed a test-helper race — it snapshotted
while the node was still `supervising`; the helper now waits for both the
corrected output and terminal `done` state. The auth Argon2 regression
timeout and integration-test waits remain generous because parallel zori
agent builds on this host made fixed 2–6 second scheduler assumptions
flaky.

**Iteration v2 (round-1 review fixes), verified 2026-12-18:** all nine
findings closed —
- HIGH admission atomicity: rerun/update-node now parse and expand outside
  the lock, then validate topology/provenance/cwd+workspace rules, claim
  (restart or continue) and apply the override inside ONE admission
  critical section; `<run>/flow.yml` persistence re-acquires the lock
  afterwards (non-reentrant mutex), so a concurrent `/patch` can no longer
  split the check from the write.
- HIGH continue without a prior workspace: workspace preparation detects
  the absence of any saved workspace or started attempt and initializes
  the first isolated worktree instead of running in the original cwd;
  dependency patches are collected for the first execution of a handoff
  too, so the continuation sees upstream edits.
- HIGH recovery isolation: every task edit persists only to the run-owned
  `<run>/flow.yml` and repoints `flow_path` there; saved/source pipelines
  are immutable boot templates, so two runs booted from one YAML recover
  their independent corrections.
- HIGH Derby judge handoff: the blind dossier is built for handoff
  continuations as well — reusing the frozen `derby-dossier.json` when
  present — so the fresh judge session keeps the blinded evidence sections
  instead of the participant-identifying standard prompt.
- HIGH watchdog turn indexing: compare/derby transcript resets rebase the
  watchdog turn window (and a mid-drive shrink re-zeroes it), so a short
  failed attempt after a long reset history retries instead of panicking.
- HIGH stale session retirement: a rerun claim clears the previous session
  handle (and bumps `detail_epoch`) at claim time, so early preparation
  failure or a queued stop never leaves a failed/stopped node with a
  handle incompatible with its new harness/model.
- MEDIUM exact id: edits must match the node id byte-for-byte — overrides
  are keyed by the untrimmed id, so whitespace-padded ids are rejected
  instead of silently confirming a correction under a different key.
- MEDIUM web `/flow` ordering: responses for one run apply in request
  order, so two quick update-node/rerun round-trips cannot revert the
  Brief to the first correction.
- LOW compact-vs-detail session merge: lazy-detail session handles merge
  into compact frames by revision within one stream instance, so a failed
  node's steer control does not flicker off while waiting for the next
  frame.

Regression coverage: `rerun_claim_retires_the_previous_session_before_execution`,
`handoff_without_prior_workspace_initializes_worktree_and_applies_dependency_patches`,
`handoff_continue_of_a_derby_judge_keeps_the_blind_dossier`,
`watchdog_retry_after_compare_transcript_reset_uses_the_new_turn_baseline`,
`update_node_persists_independent_run_flows_for_one_source_yaml`, exact-id
assertions in the validate_task_edit suite, updated persistence semantics in
`corrected_model_rejoins_the_active_level_before_the_join`, plus new web
store cases for both `/flow` orderings and both compact/detail session
orderings (`store: 172 → 180`). Two pre-existing test-helper races fixed
along the way (mid-shutdown snapshot capture; transient `supervising`
capture). Gates: fmt, clippy green (only the pre-existing tower-http
manifest warning), `cargo test --locked` 477 lib + 8/9 ACP + 17 CLI, all
12 web suites, `node --check`, `git diff --check`.

**Iteration v3 (round-2 review fixes), verified 2026-12-18:** all four
findings closed —
- HIGH workspace preparation trust: `worktree.json` provenance is written
  only after dependency patches apply cleanly (previously at allocation
  time), and a patch-conflict failure rolls the worktree back to base and
  strips every preparation record (`worktree.json`, `branch`, `base`,
  `post-deps.tree`) — including a stale record from an earlier fully
  prepared attempt — so a continue can never skip `apply_dependencies` and
  complete in a partially patched worktree. Regression:
  `patch_conflict_failure_is_not_trusted_as_a_prepared_workspace` drives a
  real two-producer conflict, asserts the failed preparation leaves no
  provenance and a base-clean worktree, then repairs upstream and verifies
  the continuation carries both patches.
- HIGH Derby dossier staleness: frozen dossiers now carry per-participant
  evidence fingerprints (sha256 of the cumulative patch artifact plus the
  arm's final output) beside the rubric and check command they already
  froze. A handoff continuation reuses the freeze only while
  `frozen_dossier_current` confirms nothing moved; a participant rerun or
  a judge-settings correction rebuilds the dossier instead of judging
  superseded evidence. Fingerprint-less legacy freezes fail safe. Covered
  by `frozen_derby_dossier_currency_tracks_participants_and_judge_settings`
  and the end-to-end `handoff_continue_of_a_derby_judge_rebuilds_a_stale_dossier`.
- HIGH watchdog operator context: compare/derby transcript resets erase
  the human turn carrying an ASK answer after the first retry, so the
  second retry's rebuilt prompt lost it. `operator_context` now
  reconstructs unmatched question/answer pairs from the surviving
  `questions` records, keeping clarifications authoritative for the whole
  watchdog cycle. Regression:
  `compare_watchdog_retries_keep_the_operators_ask_answer_after_transcript_resets`
  — the second fresh retry's prompt still contains the operator's answer
  with its original question.
- MEDIUM canvas layout race: the default `/flow` apply in the web store
  now derives positions (`layout` overlaid by live dragged positions) for
  every accepted response, not only openRun's own read, so a control
  refresh winning the token race can no longer strand reopened cards at
  (0,0). Store cases 180 → 184.

Gates: fmt, clippy green (only the pre-existing tower-http manifest
warning), `cargo test --locked` 481 lib + 8/9 ACP + 17 CLI, all 12 web
suites, `node --check`, `git diff --check`.


Iteration v4 (round-3 findings) — all three fixed, one commit pending on top of
`ee74f94`:

- HIGH post-conflict legacy escape (`src/runner/paths.rs`): a failed preparation
  now records provenance with `mode: "incomplete"` rather than deleting
  `worktree.json`. Since the record exists, `legacy_resume` (which requires the
  absence of provenance) can no longer fire for a node that once ran in an
  isolated worktree — the historical successful manifest attempts were the
  trap reviewer round 3 reproduced. Regression:
  `restart_patch_conflict_after_a_successful_run_never_falls_back_to_the_original_cwd`
  — a successful consumer whose restart hits a fresh upstream patch conflict
  fails preparation again on continue (never completes `done` in the operator's
  repository) and, once upstream is repaired, recovers into a reinitialized
  worktree carrying both patches. The v3 rollback still removes the record on
  first-initialization conflicts, and the v3 test now asserts the incomplete
  marker for the re-initialization path.
- HIGH Derby re-attempt invalidation (`src/derby.rs` `evidence_fingerprint`):
  the per-participant fingerprint now prepends the arm's attempt count. The
  reviewer showed the check command executes inside the arm worktree, where
  files ignored by `delta.patch` still move its verdict — so identical stdout
  and diff do not prove identical evidence. Any new attempt stales the freeze
  and reruns the objective check. Covered by an extension of
  `frozen_derby_dossier_currency_tracks_participants_and_judge_settings`.
- MEDIUM operator-answer chronology (`src/runner/run.rs` `operator_context`):
  reconstructed answers (question/answer pairs whose human turns were erased
  by a compare/derby transcript reset) are now inserted before the surviving
  human turns instead of appended after them. The ordering is exact, not a
  heuristic: a reset is the only mechanism that erases a human turn, so every
  reconstructed answer necessarily predates every surviving turn — the newer
  correction keeps the last word. Regression:
  `compare_retry_prompts_keep_operator_answers_in_chronological_order` — two
  ASKs across two retries, the final retry prompt carries "use CSV" strictly
  before "actually JSON, never mind CSV".

Gates: fmt, clippy green (only the pre-existing tower-http manifest warning),
`cargo test --locked` 483 lib + 8/9 ACP + 17 CLI, all 12 web suites (184 store
cases — no web changes this round), `node --check`, `git diff --check`.


Iteration v5 (round-4 finding) — fixed, one commit pending on top of the v4
commit:

- HIGH workspace-recovery trust (`src/runner/paths.rs`, `worktree.rs`), two
  mechanisms exactly as the reviewer prescribed:
  1. Write-ahead stamping: initialization now records `mode: "incomplete"`
     and deletes the stale `post-deps.tree` *before* touching the checkout.
     A crash/kill anywhere in the reset/re-apply window (or a hard death
     inside `prepare` itself, which no conflict handler reaches) now leaves
     positive evidence instead of the stale fully-prepared record. Every
     non-worktree outcome still overwrites the stamp via `record_legacy`.
  2. Corroboration of legacy records: a saved `mode: worktree` record is
     trusted only when `post-deps.tree` exists. v0.7.4 wrote the record at
     allocation time, before applying patches, while the post-dependency
     tree has only ever been written after all patches applied cleanly —
     a record without the tree means the preparation never completed, so
     the workspace is rebuilt (edits preserved by the reset's
     before-reset backup) instead of running with a subset of the
     mandatory patches.
  Plus a recovery robustness fix the new test exposed: worktree re-creation
  after the checkout was lost/corrupted uses `git worktree add -B`, because
  the stale branch otherwise blocks re-initialization permanently. Git still
  refuses if the branch is checked out in another worktree.
- Regressions (both verified to FAIL on pre-fix code, then pass):
  `continue_rebuilds_a_v074_workspace_whose_record_outlived_its_preparation`
  — hand-damaged v0.7.4-style run (record present, tree absent, only the
  first of two patches in the checkout) is rebuilt on continue with both
  mandatory patches; `interrupted_repreparation_stamps_incomplete_before_touching_the_checkout`
  — a re-initialization dying inside `prepare` (clobbered checkout) leaves
  `mode: "incomplete"` and recovers into a fresh worktree once the debris
  is cleared. Shared fixture extracted as `patch_chain_fixture`/
  `patch_chain_run` with explicit `workspace: worktree` on the consumer.
- Known limitation documented for the reviewer: a run directory already
  damaged by a v4 crash mid-repreparation (stale record *and* stale tree,
  both internally consistent) is not forensically distinguishable from a
  healthy one without content verification, which would false-positive on
  agents legitimately editing patched lines — v5 prevents all new cases
  and rebuilds the v0.7.4-detectable ones. Adjacent observation, out of
  scope: in auto workspace mode a *corruption* error inside `prepare`
  (as opposed to the base not being a git repository at all) still falls
  back to scratch, where mandatory patches can never apply.

Gates: fmt, clippy green (only the pre-existing tower-http manifest
warning), `cargo test --locked` 485 lib + 8/9 ACP + 17 CLI, all 12 web
suites (184 store cases — no web changes this round), `node --check`,
`git diff --check`.


Iteration v6 (round-5 finding) — fixed, one commit pending on top of the v5
commit:

- HIGH legacy migration (`src/runner/paths.rs`): file corroboration only ever
  proves a preparation completed *once*. The reviewer reproduced the hole in
  a real v0.7.4 run: successful consumer (both patches) → conflicting restart
  → v0.7.4 left the allocation-time `worktree.json` AND the earlier success's
  `post-deps.tree` in place, mutually consistent yet false — v5 trusted them
  and completed the continue with only the first mandatory patch. The trust
  decision now disqualifies the records whenever the latest
  preparation-relevant manifest attempt is a recorded preparation failure.
  Discriminator, verified against every recording path in `run.rs`:
  preparation failures are exactly the attempts with `status: "failed"`, an
  error, and no execution evidence (`started_at`/`cwd`/`out` all None);
  stopped-before-spawn records carry `cwd` and a `stopped` status,
  driver/spawn errors carry both `started_at` and `cwd`, and skips/stops
  never touch the workspace at all. Ordering is by `ended_at` (nonce keys
  are not chronological); same-second ties break toward distrust.
- Regression `continue_of_a_v074_run_rebuilds_the_workspace_when_the_last_preparation_failed`
  — verified to FAIL on pre-fix code: real conflicted restart (the manifest's
  failure record is genuine, written identically in every version) with the
  healthy provenance/tree restored byte-for-byte to simulate the v0.7.4
  leftover; the continue re-attempts preparation and fails on the unresolved
  conflict instead of completing in the partially patched checkout, and
  after the upstream repair recovers with both mandatory patches. The shared
  `patch_chain_fixture` tail script gained an inactive-by-default conflict
  gate for this. The test also exercises the same-second tie-break: the
  success and the failure land in one second in the fixture.
- Trade-off documented for the reviewer: a preparation that failed *before*
  the destructive reset (e.g. a transient probe error) also disqualifies the
  workspace, since the manifest cannot distinguish where preparation died —
  the conservative reinitialization archives prior content in the reset's
  before-reset backup rather than risking execution on partial patches.

Gates: fmt, clippy green (only the pre-existing tower-http manifest
warning), `cargo test --locked` 486 lib + 8/9 ACP + 17 CLI, all 12 web
suites (184 store cases — no web changes this round), `node --check`,
`git diff --check`.


Iteration v7 (round-6 finding) — fixed, one commit pending on top of the v6
commit:

- HIGH same-second data loss (`src/artifacts.rs`, `src/runner/paths.rs`,
  `src/runner/run.rs`): v6's conservative tie-break treated a same-second
  preparation failure as authoritative even when the recovery execution was
  genuinely later — the next continue reinitialized the healthy workspace,
  and `git clean -fdx` deleted ignored files no backup mechanism carries.
  Fixed exactly along the reviewer's second hint (unambiguous attempt
  ordering): `record_attempt` now stamps every record with a per-task
  insertion sequence (`details.seq`, serde-optional). The trust ordering is
  then exact for everything this version writes — insertion order, no ties.
  Sequenced attempts always order after sequence-less legacy ones (correct:
  they are written after the upgrade). Among sequence-less legacy attempts,
  where a same-second tie is genuinely unordered, the tie now prefers the
  execution — the error direction that destroys nothing: wrongly trusting a
  workspace wastes a run on missing patches (repairable), wrongly
  distrusting one wipes files irreversibly.
- Regression `continue_after_a_same_second_failure_and_recovery_keeps_the_prepared_workspace`
  — verified to FAIL on pre-fix code: conflicted restart → same-second
  recovery → planted `cache.local` (gitignored, invisible to the before-reset
  archive) → the pre-fix continue deleted it (`left: None`), the fixed one
  reuses the workspace and the file survives with both patches intact. The
  shared `patch_chain_fixture` now commits a `.gitignore` (`*.local`) at base.
- The five `AttemptDetails` construction sites in `run.rs` that enumerate
  every field gained `..Default::default()`; `record_attempt` owns the seq
  assignment under the manifest lock, so callers never set it.

Gates: fmt, clippy green (only the pre-existing tower-http manifest
warning), `cargo test --locked` 487 lib + 8/9 ACP + 17 CLI, all 12 web
suites (184 store cases — no web changes this round), `node --check`,
`git diff --check`.

Iteration v8 (round-7 finding) — fixed, one commit pending on top of the v7
commit:

- HIGH legacy same-second misordering (`src/runner/paths.rs`): in a real
  v0.7.4 journal without sequence numbers, the tie of a successful r0 and a
  same-second failed preparation r0-2 preferred the older success, so the
  post-upgrade continue trusted the stale corroborated records and completed
  `done` with only the first of the two mandatory patches. The ordering is
  now extracted into the unit-testable `preparation_ordering` and resolves
  legacy ties by the attempt artifact directory's modification time — real
  nanosecond-precision evidence that lands as the attempt writes its own
  artifacts (v0.7.4 already used the same per-attempt directory layout and
  `latest_attempt_dir` already tie-breaks this way). The realistic
  failure-after-success timeline therefore re-attempts preparation instead
  of trusting stale records.
- Genuinely unorderable journals (success and failure tied even at
  filesystem precision — one kernel clock tick) are now REFUSED before the
  workspace layer touches anything: trusting could run on a subset of the
  mandatory patches, rebuilding could wipe a healthy workspace — the operator
  decides (deliberate rerun reinitializes; the documented escape is verified
  in the test). The refusal error carries the stable `workspace-ambiguous`
  prefix and is excluded from preparation relevance, so the refusal's own
  failed-attempt record cannot poison the journal — repeated continues are
  refused again rather than silently reinitializing the preserved checkout.
  The current attempt's just-claimed directory is never accepted as evidence
  for a journal record (marginal nonce-reuse pollution when artifact
  directories were manually deleted).
- Regressions: `continue_of_a_v074_same_second_failure_run_orders_legacy_attempts_by_artifact_evidence`
  reproduces the reviewer's exact scenario — real patch chain, journal
  downgraded to v0.7.4 shape (seqs stripped, `ended_at` aligned), stale
  corroborated records reconstructed, process restart simulated by re-adopting
  the run directory — verified to FAIL on pre-fix code (`left: Done` in the
  partially patched checkout). `continue_of_an_unorderable_v074_journal_is_refused_without_touching_the_checkout`
  forces the filesystem-precision tie with `touch` and verifies refusal,
  checkout preservation byte-for-byte, refusal stability across repeated
  continues, and the deliberate-rerun escape. Five unit tests in
  `paths::ordering_tests` cover the ordering matrix including the refusal
  exclusion and the migration invariant.

Gates: fmt, clippy green (only the pre-existing tower-http manifest
warning), `cargo test --locked` 494 lib + 8/9 ACP + 17 CLI, all 12 web
suites (no web changes this round), `node --check`, `git diff --check`.

Iteration v9 (round-8 findings) — fixed, one commit pending on top of the
v8 commit:

- HIGH incomplete artifact evidence (`src/runner/paths.rs`): in a
  sequence-less same-second tie, `None` modification times sorted below
  `Some` — so an archive holding the successful attempt's directory but not
  the later failed preparation's one read the success as the latest and the
  continue completed `done` with one of two mandatory patches. The rewritten
  `preparation_ordering` treats the artifact timeline as ordering evidence
  only when it is COMPLETE across the tie: a missing directory says nothing
  about its attempt's position, so a mixed-kinds tie with any missing
  evidence is ambiguous and the continuation is refused before the checkout
  is touched. Single-kind ties still need no evidence at all, and complete
  evidence still resolves exactly.
- HIGH journal-record overwrite (`src/artifacts.rs`, `src/runner/run.rs`):
  `claim_attempt` reserved nonces only by directory presence, but a nonce
  also keys the attempt's manifest record — with both artifact directories
  missing, the first (correctly refused) continuation re-claimed `r0` and
  its refusal record silently overwrote the original successful entry; the
  second continue no longer saw the ambiguity, reinitialized the checkout
  and deleted the ignored file. The claim now skips every nonce the
  manifest already carries, so refusal (and any later) records land on fresh
  nonces and the original evidence survives indefinitely.
- Regressions, both verified to FAIL on pre-fix code:
  `continue_of_a_v074_journal_with_a_lost_failure_dir_is_refused_with_the_checkout_intact`
  (pre-fix: `left: Done` in the partially patched checkout) and
  `a_refusal_preserves_the_legacy_records_so_repeated_continues_keep_the_checkout`
  (pre-fix: the r0 record read `failed` where `done` was — overwritten —
  keys `["r0", "r0-2"]` only). The fixed runs refuse twice with the original
  records and the planted gitignored `cache.local` intact, and the
  deliberate-rerun escape completes with both patches. Shared helpers
  `conflicted_v074_journal`, `downgrade_journal_to_v074`,
  `adopt_upgraded_run`, `continue_once` now carry the v0.7.4 simulation.
  New unit test `incomplete_artifact_evidence_keeps_a_mixed_tie_ambiguous`
  covers partial evidence in both kind orders plus single-kind ties.

Gates: fmt, clippy green (only the pre-existing tower-http manifest
warning), `cargo test --locked` 497 lib + 8/9 ACP + 17 CLI, all 12 web
suites (no web changes), `node --check`, `git diff --check`.

**Release v0.7.5 (2026-12-19):** round-9 review (`review-v9`) confirmed both
round-8 fixes closed and raised one remaining legacy edge-case (`src/runner/paths.rs:247`:
restoring both v0.7.4 attempt directories via plain `cp -R` without preserving mtimes
can invert the tie-break order on a same-second legacy journal). Operator accepted
this legacy edge-case risk and approved shipping `v0.7.5` from `620fe5e`
(fast-forwarded onto `main`).

**Open:** the original per-node `approve: true` review gate is still not
implemented. Runtime CLI does not yet expose `--mode continue` or pending
node edit flags (control-plane API and console do). A browser/live-agent
smoke of the new buttons is still desirable. Legacy same-second v0.7.4
attempt-directory mtime inversion after non-preserving `cp -R` remains a
known accepted edge case.

**Next step:** consider CLI flags (`--mode continue`, pending node edits),
live browser smoke, and optional per-node `approve: true` gate in a follow-up.
