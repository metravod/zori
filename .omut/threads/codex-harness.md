---
status: active
updated: 2026-12-23
by: devin/swe-2-1-high
---
# Codex harness headless approvals and tool transport

**Goal:** keep the non-ACP Codex connector useful in unattended zori runs: tools must execute under the selected sandbox instead of hitting approval prompts that `codex exec` immediately rejects.

**Where we got:** fix committed as `f49ae74` and shipped in v0.8.3 (`41e0c05`) in `src/connectors.rs` + `docs/harnesses.md`. Confirmed on installed `codex-cli 0.177.4` that Codex has no ACP transport (`codex app-server` exists but is an experimental custom protocol, not ACP). First runs now pin `--config 'approval_policy="never"'` alongside the selected `-s` sandbox. `codex exec resume` rejects `-s`, so follow-ups pin the same approval policy and translate the effective sandbox to `--config 'sandbox_mode="..."'`; explicit task `-s/--sandbox` wins over semantic modes, and an explicit `--dangerously-bypass-approvals-and-sandbox` is carried exactly. This also repairs older Codex threads whose saved approval policy was interactive.

**Verified:**
- Live CLI probes: a pre-fix thread printed the exact approval warning on resume; the zori-shaped resume with `approval_policy="never"` + `sandbox_mode` had empty stderr and the next resume inherited the repaired policy; `sandbox_mode="read-only"` really blocked an outside write while `danger-full-access` allowed it.
- End-to-end zori probe with the debug binary (`/tmp/zori-codex-e2e-s5op6S`, run `codex-2dapproval-2de2e-1798010631911`): first Codex turn plus native `node steer` both completed, probe file became exactly `FIRSTSECOND`, `err.txt` files had no approval warning, and resume `meta.json` contained the expected config flags.
- Gates: `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (only pre-existing `tower-http` manifest warning); `cargo test --locked` — 663 lib passed + 1 ignored, 8 ACP passed + 1 ignored live probe, 23 CLI passed; `git diff --check` clean.

**Open / follow-ups:**
- Codex still has no structured permission transport in zori. Non-bypass modes are enforced sandbox-first: actions outside the sandbox fail rather than asking the operator. Interactive/AI-mediated approval brokering would require a separate connector based on the experimental `codex app-server` protocol; that is a design task, not part of this fix.
- Codex `command_execution`/`file_change` JSONL items are still not first-class zori tool-call cards; raw stdout is retained only in failure diagnostics. Decide separately whether the JSONL connector should surface them in node details or wait for an app-server transport.

**Next step:** decide separately whether to build an app-server permission-brokering connector and whether Codex JSONL `command_execution`/`file_change` items should surface as first-class zori tool-call cards.
