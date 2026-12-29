---
status: active
updated: 2026-12-29
by: claude-opus-5.5 (@architect, crew zori-dev-team)
---
# Teams / Pipelines / Research — split Runs, repeatable experiments with Derby

**Goal:** stop mixing Crews, pipeline runs and run-derby judges in one Runs list; make saved Teams and repeatable Research experiments (arms × trials → `zori derby --runs`) first-class.

**Where we got:** draft ADR [teams-pipelines-research](../../docs/design/teams-pipelines-research.md) (status proposed). P0 (RunOrigin provenance + `section` in list_runs, `mode` in /api/flows, Teams/Pipelines/Research nav, Save team) does not depend on experiment details. Both @backend (§B1–B4) and @frontend (§F1–F4) are implemented in the uncommitted working tree: desktop rail split (`Teams · Pipelines · Research · Fleet · Artifacts`, ⌥1–⌥5, `left: 'runs'` migration), `Save as team template…` with 409 overwrite retry and `/api/flows` refresh, `mode: null` `⚠` indicator, phone 3-section `PhoneRuns` segments, `web/*.test.mjs` 96/96 and all 6 browser Playwright E2E suites green. P1/P2 (experiment spec, `zori experiment run`, Research UI) wait for the operator's real experiments.

**Next step:** land and release the QA-approved P0; P1/P2 open questions in ADR §3.
