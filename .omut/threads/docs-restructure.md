---
status: active
created: 2026-12-22
updated: 2026-12-22
by: devin/claude-opus-5-5-high
---
# Docs restructure

**Done (uncommitted on `main`):** `docs/guide.md` (1426 lines) split into topic
pages — getting-started, console, flows (new reference), workspaces,
supervision, harnesses, skills, compare-and-derby, crew, orchestration, cli,
runs, remote-access — plus `docs/README.md` (index), `docs/architecture.md`
(contributors) and root `CONTRIBUTING.md`. Moved text was kept verbatim where
possible (paragraph-coverage check: only headings and deliberate edits differ);
the journal framing contract moved from user docs into architecture.
`docs/guide.md` is now a stub whose headings keep old anchors alive (published
v0.8.0 release notes and `.omut` threads link to them). Examples' doc links
updated. Stale Devin docs fixed (built-in ACP harness, `ZORI_DEVIN_BIN`).

Follow-up (same day, operator request): `skills/zori-config.md` re-audited
against `src/config.rs` and `docs/flows.md` (added devin, flow/task
`permission_mode`, flow `skills`, orchestration `max_parallel`/`timeout_minutes`,
`${env.VAR}`, the empty-`in` rule, system-owned fields, Pipeline-only scope,
per-node readiness instead of "levels"); `SECURITY.md` added with the
operator's reporting address. Pushed to `main` without a release; first packaged in the v0.8.3 release candidate.

## Open
- `docs/img/console.png` — the operator replaces it himself.
- GitHub private vulnerability reporting is disabled on the repo; enabling it
  is an operator setting (SECURITY.md currently names e-mail only).
- `docs/orchestration.md` (238 lines) and `docs/harnesses.md` (247) are still
  dense; a later pass could tighten them.

**Next step:** operator-side follow-ups remain: replace `docs/img/console.png`, decide whether to enable GitHub private vulnerability reporting, and optionally tighten the dense orchestration/harness pages in a later docs pass.
