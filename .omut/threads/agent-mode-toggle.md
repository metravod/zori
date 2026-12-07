---
status: active
updated: 2026-12-07
by: devin/SWE-2.1-medium
---
# Per-node CLI agent permission modes (D15)

**Goal:** let the operator switch any node's CLI agent off bypass mode without making the node card noisy; the control belongs in the node's Brief tab.

**Where we got:** implemented in `/srv/dev/zori-wt/agent-mode-toggle-devin` on `feature/agent-mode-toggle-devin`, branched from `v0.5.5`/`d09b239` but not yet pushed or merged.

- `PermissionMode` (`bypass`, `accept-edits`, `plan`, `default`) round-trips through flow YAML on both `Flow` and `Task`; task wins over flow, and absence keeps the harness's zori default. Node snapshots carry the effective mode for the console.
- Built-in harnesses map the semantic modes to their own flags: coddy (including real `-mode plan` plus `--permission-mode ask`), codex, opencode, claude (`manual` rather than auto-deny `dontAsk` for `default`), qwen, agy, and the documented personal `devin` harness. `pi`, `echo` and `prompt` expose no permission switch.
- First runs, dry-run previews, reruns, retries, transcript follow-ups and supported session resumes thread the effective mode. Explicit task `args` still win; an explicit `bypass` selection also restores bypass flags when a harness override narrowed the default args.
- Unsupported YAML-only non-bypass modes degrade to the harness's non-bypass default rather than silently keeping bypass. Custom harnesses can define exact mappings with `permission_modes:`.
- `GET /api/harnesses` advertises mode ids, labels and CLI args. The Brief tab has an **Agent mode** select with an explicit `bypass` choice separate from inheritance and a CLI hint; cards show only a small shield/tag when bypass is off.
- `docs/guide.md` documents the semantics and custom-harness YAML.

**Verified:** `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (only the pre-existing `tower-http` manifest warning); `env -u CHISEL_PURE_ACP_STDERR cargo test --locked` — 350/350 lib + 5/5 CLI tests. The env unset is needed in this interactive session because zori itself exports `CHISEL_PURE_ACP_STDERR`, intentionally disabling the Devin activity capture in that unrelated test. All 11 `web/*.test.mjs` suites pass with Qwen's bundled Node; `node --check` passes every `web/*.js`; `git diff --check` is clean.

**Not verified:** no browser-level clickthrough and no live paid-agent run. The mode mappings were checked against installed CLI help for coddy/codex/opencode/claude/qwen/agy/devin where available.

**Parallel work:** `/srv/dev/zori-wt/agent-mode-toggle` contains a separate committed implementation on `feature/agent-mode-toggle` at `e66d80f`. Do not fast-forward or merge either blindly; the operator should compare them. This branch additionally covers flow-level inheritance with a process-level regression test, explicit bypass restoration, per-key override merging, coddy plan resume, the Claude `manual` default, and the explicit-vs-inherited bypass distinction in the Brief select.

**Open / follow-ups:**
- Choose or merge one of the parallel implementations, then browser-verify the Brief selector and card tag with a real flow.
- A personal/global default permission mode is still not implemented; only flow and task levels are.
- Flow-specific harness overrides are resolved for execution, but `/api/harnesses` is global/personal rather than flow-aware, so the selector may not reflect a flow-only custom harness's exact mode map.
