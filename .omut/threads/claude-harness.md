---
status: done
updated: 2026-12-01
by: codex/GPT-6
---
# Claude Code harness

## Goal

Run Claude Code as a built-in Zori harness with model selection and native follow-ups.

## Where we got

The `claude` connector sends the prompt to print mode on stdin. Zori reads assistant text, the terminal result and the session ID from JSONL. The model list comes from the SDK initialize response. Follow-ups keep the Claude Code session and the task's permission and tool flags.

## Verified

The Rust format, lint and test checks passed. The parser uses a recording from Claude Code 2.1.333. With `model: haiku`, a one-node `cargo run -- run` flow asked an operator question and then recalled the token from the first prompt. A one-node `cargo run -- ui` flow returned a different remembered token after `POST /api/runs/<id>/steer`. Both pairs of attempts recorded the same session ID within their run and used Haiku 5.5. `zori models claude` returned 14 entries from the installed CLI.

## Limits

Follow-ups require Claude Code's persisted session. Live verification used the installed 2.1.333 build and the console API. Tests cover stream errors, truncated streams and the model-list parser.

[Harness guide](../../docs/guide.md#model-selection-differs-per-cli--read-this)
