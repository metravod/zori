---
status: active
updated: 2026-11-28
by: opencode/GLM-5.3
---
# Live activity for coddy tasks (stage 1) and streaming turns (stage 2)

**Problem:** A coddy print-mode task (`coddy -p … -no-stdin`) is silent on
stdout until its final answer. The node card's live line, `progress.bytes`
and the spark are fed from the harness pipes (`activity_line()` in
`src/runner/capture.rs`), so a healthy 30-minute coddy run shows
"starting…", 0 bytes and a flat spark, and the chat gets its single
`Role::Agent` turn only when the attempt ends (`src/runner/run.rs`). First
seen live in the `default-working-directory` run (kimi-k2.6, 2026-11-28):
the operator read a working agent as hung. The watchdog is NOT fooled —
`Activity` already reads coddy's `session.json` for deadline extensions —
only the display is blind.

**Data source:** coddy's per-run session store
(`<run>/sessions/<sess>/`): `session.json` (~700 B header:
`messageCount`, `messagesModTime`), `tool_calls/tc_*/meta.json` +
`args.json` (tool name + arguments), `messages.json` (full transcript,
rewritten on each event).

## Stage 1 — live card, no protocol change (done)

Implemented 2026-11-28, `opencode/GLM-5.3`:

- `Activity::poll()` in `src/watchdog/activity.rs` returns
  `SessionLive { line, messages, bytes }` when `messageCount` advanced:
  `line` is `"<tool> <path|command|query…>"` from the newest
  `tool_calls/tc_*` (clipped to 80 chars), falling back to the last
  assistant text line, else "thinking…"; `bytes` is the `messages.json`
  size (drives the spark), `messages` feeds `progress.lines`.
- `src/runner/capture.rs`: the 3 s live interval polls and caches the last
  view; when present it wins over the pipe-based line/counters in
  `push_progress`, the 30 s heartbeat reports transcript bytes in
  `RunEvent::Progress`, and the post-exit push keeps the last line.
- `src/runner/run.rs`: `Activity` is built for any coddy session even
  with `extend_on_progress: false` (display vs policy, `Activity::extend`).
- `docs/guide.md` documents the card behaviour.

**Verified:** `cargo test` 221 lib tests green (5 new `watchdog::activity`
unit tests + a `spawn_captured` integration test with a fake coddy session
store asserting the broadcast snapshots carry `edit web/panels.js`, bytes
and message count). The store-shape assumptions were taken from the real
kimi-k2.6 session of the `default-working-directory` run. **Not yet
verified live:** the browser card during a real coddy task — needs a
rebuilt `zori ui`, and the console must not be restarted while
`default-working-directory` is mid-flight (known defect: a stop mid-attempt
counts as a failure and triggers a retry). Check on the next coddy run.

**Linux defect caught by the v0.4.0 release build (fixed same day):**
`poll_reports_the_newest_tool_call_and_counters` failed on both Linux
targets — the coarse kernel clock tick gives two fast tool calls the same
directory mtime, and the `>`-only newest pick resolved the tie by
`read_dir` order, so the card line stayed stale (in production this was a
genuine nondeterminism, not only a test flake). The tie now breaks toward
the lexicographically larger `tc_*` name, which grows with the session, so
the later call wins deterministically on every platform. The macOS-only
local suite had passed only because of nanosecond mtimes.

## Stage 2 — stream turns into the chat (planned, not started)

Same poll, on `messageCount` growth diff `messages.json` by index:
- each new assistant **text** message → `emitter.append_turn(node_id,
  Role::Agent, text)` (the chat already re-renders on `turns.length` and
  auto-scrolls);
- tool messages stay out of the chat (card line only; a dim transcript
  view is an option later);
- dedup with the final turn: `run.rs` must skip its post-attempt
  `Role::Agent` push for coddy when turns were streamed (the stdout
  answer is the session's last assistant message); `n.output` still gets
  the full stdout reply for downstream tasks;
- codex/opencode get the same result nearly free: the `on_line` parser in
  `capture.rs` already parses each JSONL line live (today only for
  `ASK:`) — route `agent_message`/`item.completed` texts into
  `append_turn` too, and skip the final joined push.

## Alternative considered and rejected (for now)

Switching the coddy harness from `-p` print mode to `coddy acp` (Agent
Client Protocol) would stream structured events on stdout and reuse the
codex/opencode JSONL pipeline end-to-end. Rejected: a JSON-RPC lifecycle
replaces the verified `-c -p` + `track_args` resume scheme, and the
session-store poll gives the same operator value for a fraction of the
risk. Revisit only if coddy deprecates print-mode sessions.

**Next step:** run the next real coddy task in the console and confirm the
card live line and spark in the browser; then start stage 2.
