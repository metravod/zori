---
status: done
updated: 2026-12-12
by: devin/swe-2.1-medium
---
# OpenCode over ACP

## Goal

Migrate Zori's built-in `opencode` harness from one-shot `opencode run --format json` to the shared ACP transport (`opencode acp`) without regressing Devin ACP or the non-ACP harnesses.

## Outcome

Selected the `impl-2ddevin` arm over the parallel `impl-2dagy` arm, integrated it onto `v0.6.1`, and released it as `v0.6.2` (`f714298`, tag `v0.6.2`). The blind Derby scored the arms 8–8 but leaned narrowly to the Devin arm for shipping safety: it migrates legacy `--auto` semantics instead of passing dead flags through, rejects one-shot-only flags loudly, guards cross-harness resume, handles unsupported `accept-edits` explicitly, tracks cumulative cost baselines, and updates the operator guide. The Agy arm stayed unmerged; its useful redundant-setter insight was ported after live probing.

What integrated:

- `SessionRef::Acp { harness, id }` is the canonical ACP session handle. State/manifest decoding still accepts legacy `kind: "devin"` and one-shot `kind: "opencode"` handles and rewrites them canonically on the next save.
- The built-in connector launches `opencode acp` with no positional prompt, `--format`, `-s`, `--model`, or `--auto` argv. Legacy `--auto`/`--auto=false` become Bypass/Default approval policy; one-shot-only flags fail with a migration error.
- ACP config options select `provider/model[#variant]` (`model` plus optional `effort`/`thought_level`) and OpenCode's exact `build`/`plan` modes before `session/prompt`. Missing or rejected selections are fatal rather than silently using defaults. Redundant setters are skipped because stock OpenCode 1.19.6 can leave a no-op `session/set_config_option` unanswered.
- Resume uses `session/load`, drains replayed history, and falls back to a noticed fresh session when load is unsupported or fails. Blank, cross-harness, or non-ACP handles are rejected before spawn.
- OpenCode permission requests are answered client-side: Bypass auto-approves (`allow_once`, then `allow_always`), Default asks an interactive operator or rejects unattended, and Plan uses the read-only agent mode. `accept-edits` is rejected explicitly because OpenCode does not expose it.
- Streaming routes assistant text, thoughts, plans, cumulative terminal snapshots and unknown/service updates; downstream output remains only the final reply. Token conversion preserves cache and reasoning detail. OpenCode's cumulative USD session cost is committed as per-turn deltas using persisted per-session baselines; legacy sessions establish a baseline without charging unknown history.

## Verified on 2026-12-12

- Full gate in the integration worktree: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test` passed: 393/393 lib tests, 8/8 automated ACP integration tests plus the opt-in live Devin probe ignored, and 7/7 CLI tests. Clippy still prints the pre-existing unused-dependency warning for `tower-http` but exits successfully.
- Direct stock OpenCode 1.19.6 wire probes with isolated writable runtime storage: `initialize` advertised `loadSession`; `session/new` returned `model` and `mode` config options; real `mode=plan` and model changes returned refreshed `configOptions`; an invalid model returned `-32602`; `session/load` on the created session returned the expected config; a prompt streamed `PONG`, `usage_update` and explicit zero USD cost.
- End-to-end smoke through the built debug zori binary: `zori run` with built-in `opencode` and explicit `model: opencode/big-pickle` exited 0, downstream output was exactly `PONG`, and the manifest recorded `session: {kind: acp, harness: opencode, id: ses_…}` with exit code 0.
- Release verification: main CI and the four-target release matrix passed for `v0.6.2`; the published x86_64 Linux archive passed `sha256sum -c`, the extracted binary exactly matched the updated local install, and the installed release binary completed the 5/5 echo smoke flow. The Homebrew tap workflow completed and `Formula/zori.rb` points at the `v0.6.2` archives.
- Regression coverage added for redundant model/effort setters. The SIGTERM UI CLI test was also isolated from the machine's real `~/.zori/auth.json`, fixing the integration-only `authentication required` failure seen after rebasing onto `v0.6.1`.

Remaining optional hardening, not blocking this integration: a live operator-interactive permission turn and a restart/resume cost comparison against OpenCode's own UI. Both paths are covered by the fake-agent integration suite, and the underlying stock wire operations used by them were probed directly.

[OpenCode harness guide](../../docs/guide.md#model-selection-differs-per-cli--read-this)
