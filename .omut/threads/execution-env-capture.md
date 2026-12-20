---
status: active
updated: 2026-12-20
by: devin/swe-2-1-high
---
# Zori-owned execution environment and capture hygiene

**Goal:** P1 resource remediation scope 2/3 — put harness temp/build state under a zori-owned, inventoried layout; keep generated dependency/build output out of transferable patches without silently discarding meaningful work; preserve worktree/task/flow, retry/steer/continue, patch-conflict, binary-patch and untracked-source compatibility. Live `/srv/dev/zori-runs`, `/srv/dev/zori-flows` and the running server were not touched.

**Where we got:** implemented as an **uncommitted** cumulative diff in `/srv/dev/zori-runs/resource-2dremediation-2dp1-2dmobile-1797685372370/tasks/env-2dand-2dcapture/work`, layered on the equally uncommitted artifact-offload-v3 state. Do not treat the detail-journal format beneath it as settled: `artifact-review-v3` again returned `request-changes`; this node only avoids making that storage contract worse. The artifact-offload-v3 worktree remains authoritative for its own scope and was not modified.

## Execution layout and env contract

- `ZORI_OWNED_DIR=<run>/zori-owned` is the ownership boundary for disposable execution state.
- `TMPDIR`/`ZORI_TMPDIR=<run>/zori-owned/tmp/<task>/<attempt>` is fresh for every execution (`r0`, `r1`, steer nonce), so retry temp state cannot contaminate the next attempt. On Windows the same directory is also exported as `TEMP` and `TMP` because many native tools ignore the POSIX variable.
- `ZORI_BUILD_DIR=<run>/zori-owned/build/<task>` and `CARGO_TARGET_DIR=<build>/cargo-target` are shared by that task's retries/steers. This is the deliberate cost tradeoff: no cold Rust build for every retry, while independent tasks do not share or contend over a target dir. `CARGO_HOME` and other registry/dependency caches intentionally keep normal user-level reuse.
- Zori installs these defaults before connector/task env; explicit connector/task values still win per key. If overridden, the effective location is outside zori's retention boundary by operator choice. Env values never enter `meta.json`, only names.
- Every allocation writes `zori-owned/inventory/<task>/<attempt>.json` (schema 1). Run-relative `paths` are authoritative; `absolute_paths_at_creation` are diagnostics only. Machine-readable `ownership`, `disposable`, `user_source_allowed`, `env_defaults` and `retention` fields distinguish attempt temp state (`scope: "attempt"`, not reused, `attempt-terminal`) from task build caches (`scope: "task"`, reused, `task-inactive`).
- Allocation refuses pre-existing symlinked/non-directory components in zori-owned paths so zori itself does not write through a planted link. This is inventory hygiene, **not** an OS sandbox; children retain normal filesystem permissions and can mutate the tree afterwards.

## Capture contract

Capture still uses binary-capable Git patches and preserves tracked/index changes. Before zori's own implicit `git add -AN`, working-tree-only files below these exact directory components are excluded at any depth: `target`, `node_modules`, `.venv`, `venv`, `__pycache__`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox`, `.next`, `.nuxt`, `.turbo`, `.parcel-cache`, `.gradle`, `DerivedData`, `Pods`, `coverage`, `zori-owned`.

The rules are deliberately conservative and exact-component based: `src/targets/...` is unaffected, a plain file named `target` is unaffected, and ambiguous `build`/`dist`/`out` names are **not** excluded merely by name. Skipped candidates are audited in `diffstat.json.capture_exclusions` (collapsed-path count, up to 32 examples, matched rules); the audit uses Git's collapsed `--directory` form so a huge wholly untracked tree does not reintroduce a per-file memory spike. Files already tracked by Git still diff normally, and an otherwise untracked/ignored generated path can be deliberately included by staging it (`git add`/`git add -f`) before process exit. Capture never deletes those files; they remain in the retained worktree. Git-ignored files are still not bulk-captured, consistent with D16's secret/machine-local-state risk decision.

## Regression coverage added

- Shell harness env layout, meta env keys, inventory shape and sanitized task paths.
- Deliberate connector/task overrides for `TMPDIR` and `CARGO_TARGET_DIR`.
- Fresh `TMPDIR` but reused task cargo cache across watchdog retry; fresh temp plus reused build cache across steer.
- ACP harness env propagation using the fake ACP agent.
- Capture exclusion of root and nested generated directories, collapsed audit entries that do not grow per file inside one generated tree, preservation of meaningful untracked text and binary files, preservation of tracked content below `target/`, exact-component non-exclusion (`src/targets`), explicit staging escape hatch, patch/delta/result consistency, and generated files remaining in the retained worktree.
- Unit coverage for exact-component classification/exclusion accounting and unsafe zori-owned path refusal.

## Handoff to `retention-gc`

1. Discover allocations through `<run>/zori-owned/inventory/<task>/<attempt>.json`; do not scan user worktrees to infer this layout. Validate `schema == 1` and treat run-relative `paths` as authoritative because runs can move.
2. Trust the inventory as a map of intent, not as proof of quiescence or current symlink safety. Before deleting, reconcile with run/node terminal state and lstat every path component; never follow symlinks. A child could have replaced directories after allocation because no OS sandbox exists yet.
3. `tmp` entries are attempt-local and disposable after the attempt is terminal. `build`/`cargo_target` are reusable caches and safe only when no attempt for that task is active. All are marked disposable/no-user-source, but deletion still needs dry-run-first operator visibility.
4. Generated files excluded from patches inside worktrees are not zori-owned inventory entries. They remain part of the retained worktree and should be removed only as part of an explicit whole-worktree/run retention decision, not by interpreting `capture_exclusions` as deletion authorization.
5. A future sandbox can use the same layout as a stable boundary, but it must be implemented separately; this node deliberately did not enforce filesystem isolation.

## Residual risks / open tradeoffs

- No OS sandbox or network/filesystem confinement was added.
- `build`, `dist` and `out` remain capture-visible because those names are often meaningful source. High-confidence generated trees are filtered and audited; a meaningful file inside one of those trees needs tracked/index intent (normally `git add`) to be captured.
- Ignored meaningful files remain outside bulk capture under D16; `git add -f` is the explicit intent mechanism.
- Per-task cargo target caches duplicate compile artifacts across parallel tasks in exchange for isolation and retry reuse.
- Non-Cargo build systems need their own env conventions or the capture exclusion list; only Cargo receives a tool-specific target redirect.
- Ambient process-env `TMPDIR`/`CARGO_TARGET_DIR` is superseded by zori-owned defaults; connector/task env is the documented override channel. A long run-root path can make Unix sockets created directly in `$TMPDIR` exceed the platform `AF_UNIX` `sun_path` limit; zori documents this limit and does not silently fall back to ambient `/tmp`, so socket-heavy tools need an explicitly configured shorter operator-managed `TMPDIR` outside the retention boundary.
- The underlying artifact-offload storage contract is still under review and must not be treated as stable until artifact remediation is approved.

## Verification

Final gates in this worktree: `cargo fmt --check` clean; `cargo clippy --locked --all-targets -- -D warnings` exit 0 with only the pre-existing `tower-http` unused-dependency manifest warning; `cargo test --locked` green (**579 lib passed + 1 ignored**, **8/9 ACP** with the live probe ignored, **20/20 CLI**, 0 doc tests); all **12/12** `web/*.test.mjs` suites green plus `node --check web/panels.js` under Node **v22.23.5**; `git diff --check` clean. Manual smoke used only temporary fixture roots.

**Next step:** `backend-review-v2` should inspect the cumulative `retention-2dgc-2dv2/work` diff, including the documented TMPDIR socket-path limit and Windows `TEMP`/`TMP` mitigation, together with retention-gc and artifact remediation rather than treating any layer as committed.

## Downstream consumption 2026-12-19

`retention-gc` consumed the schema-1 inventory contract in its own uncommitted worktree. It validates exact semantic run-relative canonical paths, ownership/disposability/retention fields, terminal/lock/age evidence and symlink boundaries before any deletion; it does not treat capture exclusions as deletion authority. See [retention-gc thread](retention-gc.md) for the complete safety model and review handoff.
