---
status: active
updated: 2026-12-08
by: devin/SWE-2.1-medium
---
# Per-node CLI agent permission modes (D15)

**Goal:** let the operator switch any node's CLI agent off bypass mode without making the node card noisy; the control belongs in the node's Brief tab.

**Where we got:** the Devin implementation was selected as the winner of the two parallel Derby arms and is now merged into local `main` (fast-forward, not pushed). The canonical integration branch remains `integration/agent-mode-toggle` in `/srv/dev/zori-wt/agent-mode-toggle-integration`, based on `v0.5.5`/`d09b239` and carrying `c741635` plus the comparison record.

- `PermissionMode` (`bypass`, `accept-edits`, `plan`, `default`) round-trips through flow YAML on both `Flow` and `Task`; task wins over flow, and absence keeps the harness's zori default. Node snapshots carry the effective mode for the console.
- Built-in harnesses map the semantic modes to their own flags: coddy (including real `--mode plan` plus `--permission-mode ask`), codex, opencode, claude (`manual` rather than auto-deny `dontAsk` for `default`), qwen, agy, and the documented personal `devin` harness. `pi`, `echo` and `prompt` expose no permission switch.
- First runs, dry-run previews, reruns, retries, transcript follow-ups and supported session resumes thread the effective mode. Explicit task `args` still win; an explicit `bypass` selection also restores bypass flags when a harness override narrowed the default args.
- Unsupported YAML-only non-bypass modes degrade to the harness's non-bypass default rather than silently keeping bypass. Custom harnesses can define exact mappings with `permission_modes:`.
- `GET /api/harnesses` advertises mode ids, labels and CLI args. The Brief tab has an **Agent mode** select with an explicit `bypass` choice separate from inheritance and a CLI hint; cards show only a small shield/tag when bypass is off.
- `docs/guide.md` documents the semantics and custom-harness YAML.

**Verified:** independently rerun on the integration branch 2026-12-08: `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (only the pre-existing `tower-http` manifest warning); `env -u CHISEL_PURE_ACP_STDERR cargo test --locked` — 350/350 lib + 5/5 CLI tests. The env unset is needed in sessions spawned by zori because zori exports `CHISEL_PURE_ACP_STDERR`, intentionally disabling the Devin activity capture in that unrelated test. All 11 `web/*.test.mjs` suites pass with Qwen's bundled Node; `node --check` passes every `web/*.js`; `git diff --check` is clean. A headless-Chromium clickthrough on desktop passed 8/8 targeted checks: the Brief selector appears for agy, shows inherited flow default separately from explicit bypass, selects Plan with the `--mode plan` CLI hint, shows the small card tag only for non-bypass, keeps explicit bypass selected without a badge, and clears an incompatible mode when switching to pi.

**Not verified:** no live paid-agent run and no phone-width clickthrough. The mode mappings were checked against installed CLI help for coddy/codex/opencode/claude/qwen/agy/devin where available.

**Comparison:** the parallel implementation is preserved on local archive branch `archive/agent-mode-toggle-agy` at `e66d80f` (its old `/srv/dev/zori-wt/agent-mode-toggle` checkout was removed during cleanup). Direct review found no unique winning piece in it: the Devin implementation is a superset for the shared behavior and additionally fixes explicit bypass restoration, per-key `permission_modes` override merging, coddy `--mode plan` first-run/resume handling, Claude `manual` rather than auto-deny `dontAsk`, flow-level inheritance covered by a process regression test, and explicit-vs-inherited bypass in the Brief select. The Devin variant was therefore selected wholesale rather than hunk-merging the two.

**Open / follow-ups:**
- Push `main`/publish when the operator chooses; local `main` is ahead of `origin/main`.
- The unrelated Node Continue plan that was dirty in the old main checkout is preserved exactly on local branch `meta/node-continue-plan` (`ecdfb45`) and still needs a deliberate reapply/review decision.
- A personal/global default permission mode is still not implemented; only flow and task levels are.
- Flow-specific harness overrides are resolved for execution, but `/api/harnesses` is global/personal rather than flow-aware, so the selector may not reflect a flow-only custom harness's exact mode map.
