---
status: open
updated: 2026-12-15
by: agy/gemini-4-neon-high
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

## Next
- `validate`: rerun isolated gate, build integrated binary, run isolated live assisted smoke (single-reviewer review loop + planner subgraph batch with independent helper + invalid batch atomicity check) on a separate localhost port with temporary runs/flows roots.
- `review`: independent code and evidence review for release readiness.
