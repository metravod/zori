---
status: active
updated: 2026-12-01
by: codex/GPT-6
---
# Verify the merged Claude Code, pi and Qwen Code harnesses

**Goal** — Exercise model selection, session resume and downstream output through Zori with the installed CLIs and configured providers.

**Where we got** — Merged `harness/claude-code` (`979e7b0`), `harness/pi` (`5bf8ad3`) and `harness/qwen-code` (`551f916`) in order. Resolved the shared registry, session, runner, model and documentation changes. Qwen repeats the task model on resume, while Claude Code restores its model from the saved session. The CLI inventory and catalog have no experimental connector entry. [Harness guide](../../docs/guide.md#model-selection-differs-per-cli--read-this)

**Verified live on the merged code** — Claude Code 2.1.333 returned 14 entries for `zori models claude`. In a two-node terminal flow with `model: haiku`, Claude asked a blocking question, then recalled a token from the first prompt and combined it with the answer. The two attempts had the same session ID and both used `acceptEdits`. The dependent node received the final text. An isolated console probe with missing executable paths confirmed `found=no`, `executable_found: false` and the Planner label `NOT installed` for all three harnesses. [Claude Code branch checks](claude-harness.md)

**Verified by automated checks on the merged code** — `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, 257 library tests, 3 CLI tests and 93 web unit checks. Recorded stream samples cover all three parsers. The branch reviews also ran pi 1.7.0 and Qwen Code 0.29.1 against local model stubs. [pi branch checks](pi-harness.md) · [Qwen stream fixture](../../tests/fixtures/qwen-stream.jsonl)

**Next step** — After installing any missing CLI and configuring providers, run `zori models pi` and `zori models qwen`. Run one task with each listed model, steer the completed node through the console and confirm that the session ID, conversation history and model carry over.
