---
status: done
updated: 2026-12-07
by: agy/gemini-4-neon-high
---
# Antigravity (`agy`) harness

## Goal

Run Antigravity CLI (`agy`) as a built-in Zori harness with model discovery, streamed replies, per-turn token usage, chunked `ASK:` detection, and native conversation resume.

## Where we got

The `agy` connector runs `agy --input-format text --dangerously-skip-permissions` with the prompt on stdin (keeping large and dash-leading prompts out of argv) and `--output-format stream-json` for tracked runs. A task or personal override can replace the bypass flag with `--mode <mode>` or `--dangerously-skip-permissions=false`. Follow-ups resume via `--resume <conversation_id>`, preserving the task's `--model` and flags while stripping session flags only after `conn.command`. `parse_agy_jsonl` assembles `text_delta` chunks per `step_index`, extracts per-turn token usage from `step_update` `DONE` events (falling back to `result.usage` without double-counting resumed turns), and refuses phantom session IDs on startup errors. Live capture buffers `text_delta` chunks to newline/step boundaries so `ASK:` lines split across chunks still park cleanly. Model discovery runs `agy models` and parses tab- or space-separated `<id>` + display name rows.

## Verified

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, 342/342 lib tests + 5/5 CLI tests passed (`node` is absent from PATH on this machine, so web suites were not re-run; only `.hz-agy` in `web/styles.css` changed).
- Live CLI probes against `agy 1.5.25`: `zori harnesses`, `zori models agy` (20 models), `zori catalog` (`discovery: "listed"`, `supports_resume: true`), direct stdin `--resume` round-trip, and a live 2-node `zori run` (`agy` with `gemini-4-hydrogen-low` → downstream `echo`) that recorded `SessionRef::Agy` and passed the reply downstream.
- Automated tracked test exercises chunked `ASK:` delta reassembly, `Waiting` park, `answer()` → `--resume` + `--model`, downstream delivery, and cumulative per-turn token usage.

## Limits

Follow-ups require Antigravity's persisted conversation. Default model is not read from `~/.gemini/antigravity-cli/settings.json` (`default_model: null`). Live console browser steering was not exercised; resume + `ASK:` were verified through the tracked runner and direct CLI probes.

[Harness guide](../../docs/guide.md#model-selection-differs-per-cli--read-this)
