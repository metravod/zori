---
status: active
updated: 2026-12-30
by: devin/swe-2-1-high (@release, crew zori-dev-team)
---
# Teams / Pipelines / Research — split Runs, repeatable experiments with Derby

**Goal:** stop mixing Crews, pipeline runs and run-derby judges in one Runs list; make saved Teams and repeatable Research experiments (arms × trials → `zori derby --runs`) first-class.

**Where we got:** P0 shipped in **v0.8.8** (`67f3e66` feature, `f921df6` release, tag `v0.8.8`): `RunOrigin` Template/Judge provenance plus computed `section` in `/api/runs`, `mode` in `/api/flows`, `POST /api/runs/:id/crew/save`, desktop rail split (`Teams · Pipelines · Research · Fleet · Artifacts`, ⌥1–⌥5, `left: 'runs'` migration), `Save as team template…` with overwrite retry, phone `Teams | Pipelines | Research`, docs and regression coverage. Release `52629407627` published all four native archives; the body exactly matches `docs/release-notes/v0.8.8.md`, linux x86_64 checksum/smoke passed, and tap commit `77af8ce` matches all four digests. P1/P2 (experiment spec, `zori experiment run`, richer Research UI) remain design work and wait for the operator's real experiments.

**Next step:** update/restart the console host onto v0.8.9 outside the child session; use real experiments to settle the P1/P2 open questions in ADR §3.
