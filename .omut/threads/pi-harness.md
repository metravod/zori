---
status: done
updated: 2026-12-01
by: codex/GPT-6
---
# pi harness

**Goal:** Run the pi coding agent (`@earendil-works/pi-coding-agent`) as a built-in harness at OpenCode's level: per-run model, tracked session with steering and resume, JSONL reply parsing, model listing, catalog, docs.

**Where we got:** Branch `harness/pi` adds the built-in connector, tracked execution, model discovery and catalog entry. A first run uses `pi -p --mode json --session-dir <dir> --session-id <id>`. A steer opens the saved id with `--session`. Both receive the prompt on stdin. The runner verifies the stream header, final assistant message and session-level completion. Intermediate tool commentary stays out of the result passed to dependent nodes.

**Verified live:** Official Linux x64 pi 1.7.0, checked against its release SHA256SUMS and `--help`, with an isolated home and a loopback OpenAI-compatible endpoint. `zori models pi` listed `fixture/lab/nested`. The initial prompt began with `@`, and the selected model used the `:high` thinking suffix. On a console API steer the provider received the first user message, the assistant reply and the follow-up. This also worked with an explicit `--api-key`. With the session file removed the steer failed before contacting the provider. Long flow and node names completed successfully. A custom provider and nested model ID containing spaces round-tripped from the model list through a real request. A local HTTP 400 produced exit 0 from pi in JSON mode and a failed zori task with the provider diagnostic. With pi off PATH, discovery reported `found=no`, the catalog reported `executable_found: false`, and the planner inventory showed `NOT installed`.

**Automated coverage:** [basic.jsonl](../../tests/fixtures/pi/basic.jsonl) is stdout from the release CLI and local endpoint. The tool/retry fixture is based on the protocol documentation. Tests exercise malformed streams, aborts, retries, model selection, prompt delivery and watchdog steering. External provider authentication, model quality and other pi versions are outside the live checks.
