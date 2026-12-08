---
status: active
updated: 2026-12-08
by: agy/gemini-4-neon-medium
---
# Live activity for coddy tasks (stage 1) and streaming turns (stage 2)

**Problem:** Coddy print-mode tasks (`coddy -p … -no-stdin`) stay silent on stdout until completion, leaving cards stuck on "starting…" and chat empty until exit even though the watchdog reads `<run>/sessions/<sess>/` (`session.json`, `tool_calls/tc_*`, `messages.json`).

## Stage 1 — live card (done, shipped in v0.4.0)
- `Activity::poll()` (`src/watchdog/activity.rs`) returns `SessionLive { line, messages, bytes }` on `messageCount` advance: newest `tool_calls/tc_*` (breaking same-mtime Linux ties by lexicographically larger `tc_*`), fallback to last assistant line or `"thinking…"`, `messages.json` byte size for spark.
- `src/runner/capture.rs` polls every 3 s and feeds `push_progress` and 30 s heartbeats; `src/runner/run.rs` builds `Activity` even when `extend_on_progress: false`.
- Verified: unit + `spawn_captured` integration tests (221+ Rust tests) and Linux release build after the mtime-tie fix.

## Stage 2 — stream turns into chat (planned)
- On `messageCount` growth, diff `messages.json` by index and push each new assistant text message via `emitter.append_turn(node_id, Role::Agent, text)` (keep tool calls on card line only).
- Skip the post-attempt `Role::Agent` push for coddy when turns were streamed; keep full stdout in `n.output` for downstream tasks.
- Route codex/opencode `on_line` JSONL `agent_message`/`item.completed` texts into `append_turn` the same way.

## Alternative rejected (for now)
- Switching coddy to `coddy acp` replaces the verified `-c -p` + `track_args` resume scheme for little extra operator value; revisit only if coddy deprecates print-mode sessions.

**Next step:** confirm the live card line and spark in a browser on a real coddy run, then implement stage 2 turn streaming.
