---
status: done
updated: 2026-12-16
by: coddy/qwen3.8-27b
---

# Runtime subgraph spawn + Planner Husky v1

## State
Integrated all five parallel arms (`backend`, `cli`, `ux`, `planner-impl`, `docs`) onto branch `integration/planner-subgraph-orchestration` (branched from `main` at `05308c2`).

## Reconciled contract decisions
- Single-node `--independent` uses explicit `"after": []` on `POST /api/runs/:id/spawn`; omitting `after` keeps v0.7.1 implicit caller dependency.
- `--file` conflicts with all single-node spawn flags including `--independent` (documented in `docs/guide.md` and enforced in `src/main.rs`).
- Team Context (`src/team.rs`) advertises `zori spawn --file "$ZORI_TASK_WORK/subgraph.yml" --reason "<reason>"` when orchestration spawn is available and injects context when `zori-subplanner` is attached.
- Dynamically spawned tasks already carrying `zori-subplanner` do not get `zori-team` auto-appended (`src/runner/orchestration.rs`).
- Pending and restart-stale (`recovered_at.is_some()`) downstream nodes are rewired behind formal reviewers; docs aligned with `can_rewire`.

## Review follow-ups addressed (2026-12-16, coddy/qwen3.8-27b)
Independent `review` returned `request-changes`; all findings were verified against the code and fixed:
- **Medium — misleading downstream example.** `examples/planner-subgraph.yml` and `docs/guide.md` claimed the caller-side `wrap-up` (`depends_on: [planner]`) reports how each delegated part landed. It does not — it runs when the planner returns, before the batch finishes/approves. Reworded to a delegation record and pointed the outcome report to the in-batch `finalize` node; added an explicit "downstream siblings do not wait for the batch" note to the guide and to `skills/zori-subplanner.md`.
- **Medium — valid implement→test→review batch rejected.** `wire_spawn_reviews` rewired a node the *reviewer itself* depends on (a review input) behind the reviewer, tripping a spurious `cyclic review dependencies`. Now such nodes are left ungated; only a pre-existing committed consumer the reviewer also needs is refused. New test `spawn_batch_allows_reviewer_depending_on_its_own_inputs`.
- **Low — `self`-named node.** Rejected in `plan_spawn` (single admission path) and pre-checked in `zori spawn --file`; `self` is the reserved caller alias. New test `spawn_batch_rejects_node_named_self`.
- **Low — Fleet disk read under the admission lock.** `expand_spawn_huskies` now receives presets loaded *before* `lock_graph` (skipped entirely when no task names a husky), restoring the pre-change hot path.
- **Low — documented indirect-downstream rewiring** and the in-batch-report rule in the review-holds section.
- **Deliberately not changed:** the CLI `reviews ∈ depends_on` check runs before `self`→caller resolution so its `== "self"` short-circuits are inherent (server `graph.rs` stays authoritative); naming the offending field inside a `deny_unknown_fields` enum error (hidden by CLI, high-effort/low-value).

## Gate (2026-12-16, isolated `CARGO_TARGET_DIR=/tmp/zori-release-target`)
`cargo fmt --check` clean, `cargo clippy --locked --all-targets -- -D warnings` clean (only the pre-existing cargo `unused-dependencies` manifest warning on `tower-http`), `cargo test --locked` → **448 lib + 8/9 ACP + 16 CLI** pass. No `web/` files touched by these fixes; Node is not installed on this host, so the 12 `web/*.test.mjs` suites run in CI (they were green at `validate`/`integrate` and are unaffected).

## Next
Shipped in **v0.7.2** (`4ee76e7` on `main`, tag `v0.7.2`, CI + 4-target release matrix + GitHub release + Homebrew tap green, 2026-12-16). No open follow-ups.

