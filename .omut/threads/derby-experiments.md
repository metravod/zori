---
status: active
updated: 2026-12-25
by: devin/swe-2-1-high
---
# Scientific, pipeline, and whole-run Derby

**Goal:** make Derby a repeatable experiment surface across trial conditions, pipeline-shaped arms, and comparisons of whole pipeline runs.

**Where we got:** implemented as one selective feature volume and shipped in **v0.8.5** (`aa3665c`, release commit `5c4a320`, tag `v0.8.5`). P1 adds `condition` trial groups, repeated checks with `flaky`, shared panel blinding and dossier provenance; P2 adds `arm`-labelled pipeline subgraphs with bounded per-stage evidence and a pipeline rubric; P3 adds `zori derby --runs` for blind inter-run comparison with run-level evidence/rubric, optional Fleet/personal husky-provided judge pair, terminal-worktree checks and honest `worktree-gone` degradation. Design sources: [derby-science](../../docs/design/derby-science.md), [derby-pipeline](../../docs/design/derby-pipeline.md), [run-derby](../../docs/design/run-derby.md).

**Verified:** QA PASS/GO in `art-298` and `art-323`; release gates on isolated `CARGO_TARGET_DIR=/srv/dev/tmp-cargo/release-v083` were green (`fmt`, clippy, 703 lib + 1 ignored, 8 ACP + 1 ignored, 23 CLI), web units 93/93, Chromium Derby/failover/node-transcript/dialogue desktop+phone e2e, echo smoke 5/5, and no-spend CLI validation smokes for missing harness/arity. Main CI `51738839765`, Release `51739290575` (four native targets + publish on the retry after a GitHub aarch64-macOS runner-acquisition cancellation) and tap update `51747710417` are green; the published body exactly matches the hand-written note, linux x86_64 checksum `b3f9d122e020a4ad8aad087a570eb2778b8538566b63063f5ca839035eeffab8` matches, the extracted binary reports `zori 0.8.5` and passed echo smoke 5/5, and formula commit `a90e279` matches all four digests. A first full local run exposed a pre-existing failover-test cleanup race; test-only fix `4349950` makes teardown wait for drivers/persistence and the isolated+full suites pass.

**Not verified:** no paid-provider live `zori derby --runs` judge was run during release; the command was exercised only through validation smokes, Rust coverage and browser fixtures. Physical mobile verification remains with the existing mobile threads. The console host binary reports `zori 0.8.4` and `zori update --check` sees v0.8.5; updating/restarting the service remains outside the child session.

**Open:** QA left one non-blocking backend follow-up: add a few `cmd_derby` validation regression tests to `tests/cli.rs` (notably arity, pipeline-kind rejection, duplicates/`.`, and unresolved harness/model). A real low-cost live run-derby smoke would be useful once the operator approves provider spend.

**Next step:** `@backend` should add the CLI validation regression tests; after that, run one small live `zori derby --runs` comparison when provider use is acceptable.
