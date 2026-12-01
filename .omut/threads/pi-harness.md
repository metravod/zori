---
status: open
updated: 2026-12-01
by: devin/claude
---
# pi harness

**Goal:** Run the pi coding agent (`@earendil-works/pi-coding-agent`) as a built-in harness at OpenCode's level: per-run model, tracked session with steering and resume, JSONL reply parsing, model listing, catalog, docs.

**Where we got:** Branch `harness/pi`. The connector runs `pi -p` with the prompt on stdin, because in argv pi parses a leading `@` as a file argument even after `--`. `model: provider/model` splits at the first `/` into `--provider`/`--model`; a bare id goes to `--model` alone. Tracked runs add `--mode json --session-dir <run>/sessions --session-id <zori id>`. A resume reopens the same id in the same cwd, leaves out `--model` and replays the task args. The parser reads the session header id and the assistant `message_end` events. The verdict comes from the last assistant `stopReason`, because JSON mode exits 0 on model errors. It also flags a stream that ends before `agent_end`. A resume where pi warns "No project session found" fails instead of passing off a fresh session as a steer. `pi --list-models` table rows become `provider/model`.

**Verified:** Only unit and tracked tests against fake `pi` scripts and fixtures built from pi's `docs/json.md` and `docs/message-types.md`. Flags were checked against `docs/cli.md`, `docs/sessions.md` and the v1.7.0 source (`cli/args.ts`, `main.ts`, `modes/print-mode.ts`, `cli/list-models.ts`). Live checks: `zori harnesses` shows pi as `found=no`, the planner brief says NOT installed, and `zori catalog` gives `executable_found: false`. The `--dry-run` argv looks right.

**Next:** When pi is installed, run a live round-trip: a first run with `model: <provider>/<model>`, then a console follow-up that must recall turn 1. Record a real `--mode json` stream as a fixture next to the doc-built ones. Check the exact wording of the `--session-id` miss warning and the `--list-models` layout on that version.
