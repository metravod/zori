# Supervision: the watchdog and questions

One engine drives both front ends: the console and `zori run` supervise
first runs, reruns and their automatic follow-ups the same way. A manual
chat steer runs once. In the terminal, a blocking question prints `ASK:`
and waits for your answer on stdin; with stdin redirected (or at EOF) the
run continues unattended and auto-answers.

## How the watchdog reacts

- At an agent's deadline zori checks the last ten minutes for fresh
  stdout bytes (including a partial line) or a new transcript write from the
  current Coddy session. With evidence of activity, the same attempt gets ten
  more minutes and the node transcript records the reason. Each extension
  requires fresh evidence. Silence, stderr diagnostics and Zori heartbeats
  alone leave the deadline in force. Set `watchdog: {extend_on_progress: false}`
  on the flow or a task for a hard timeout.
- **An unfinished reply** (the `<response clipped` marker, empty assistant text,
  or an entire reply consisting of placeholders such as "Continuing…") is **nudged**: the *same* session is resumed with a message that
  orders the model to stop working and produce the final answer now — a naive
  "continue" would feed the very loop that killed the node.
  If the last nudge also yields an unfinished reply, the node fails.
- **Coddy's step limit** applies to one turn. Coddy can exit successfully
  with a progress report on stdout and an `agent.max_turns` notice on stderr.
  With a nudge available, Zori asks the same session once for the requested
  result using its existing history. The prompt asks Coddy to report completed
  work and checks, and to flag outstanding work with `ZORI_INCOMPLETE`.
  An unfinished or failed summary leaves the node failed and its transcript
  available for manual continuation. With no nudges left, the original
  partial report is retained as a failed attempt.
- **OpenCode can finish a report after a tool requested interactive input.**
  If its final step closes with `stop` and OpenCode subsequently reports the
  cancelled input request, the watchdog checks the final step's text. A usable
  reply goes downstream immediately. The attempt retains the original exit
  code, diagnostic and raw stream, and the node chat records the decision.
- **A failed attempt** (timeout, non-zero exit, a Codex, OpenCode, Claude Code, pi, Qwen Code or Antigravity stream error,
  an interrupted model turn, or a standalone diagnostic such as `connection lost` or
  `usage limit exceeded`) is **retried from
  scratch** — a fresh session, a fresh attempt dir (`r1`, `r2`, …).
  Deterministic driver errors (a broken prompt, a missing binary) are not
  retried. The manifest records the reason alongside the actual exit code.
  Failed Codex, OpenCode, Claude Code, pi, Qwen Code and Antigravity attempts retain the
  captured event stream in `stdout.log`.
- **Blocking questions** use a standalone `ASK: Which branch?` line. The agent
  ends its turn and the node waits for the operator: in the console through
  the node chat or the run's **Questions** menu, in `zori run` through a
  terminal prompt.
- **Inline questions** use `ASK_INLINE:`. The console displays them as soon as
  the CLI emits the assistant message. The agent can finish independent work
  during this turn. Either prefix accepts plain text or a single-line payload
  such as `ASK_INLINE: {"question":"Report format?","options":["CSV","JSON"]}`.
  Choose an option or enter a free-text answer in the node chat or the attached
  run's **Questions** menu. The tab title flags pending questions.
- At the end of the turn, the node waits for **all** outstanding answers.
  Replies can arrive in any order. Zori passes them together on the next turn
  of the same session. The node releases its execution slot while parked.
  Its dependents wait for its result while independent branches continue.
  `ask_timeout_secs` starts at this boundary and defaults to unlimited.
  Reloading the page restores the attached run and its pending questions.
  Restarting the server leaves interrupted nodes stale, with their saved
  questions and answers visible in the chat history.
- **Unattended mode** (overnight): `watchdog: {unattended: true}` swaps the
  preamble for "nobody will answer — assume and proceed", and a question
  that slips through anyway is auto-answered with exactly that, capped at
  two canned answers per node.

## Records and configuration

Every automated action is recorded honestly: a `zori` **system turn** in the
transcript (never masquerading as you), one artifact dir per attempt
(`r0`, `r1`, `t<secs>` for every resume — nudge, answer or steer alike), and
the manifest indexes them all. The knob block, flow-wide with per-task
overrides on any field:

```yaml
watchdog:
  unattended: true      # "don't ask" preamble + canned auto-answers
  ask: true             # teach the ASK: protocol (default)
  nudges: 1             # auto-continues for unfinished replies (default 1)
  extend_on_progress: true # extend an active attempt at its deadline
  retry: 1              # from-scratch retries for failed attempts (default 1)
  ask_timeout_secs: 0   # how long a parked question waits (0 = forever)
tasks:
  - id: fixes
    watchdog: {nudges: 3, retry: 0}   # per-task override, rest inherited
```

Absent block = the defaults shown (the supervisor is on; `ask: false` +
`nudges: 0` + `retry: 0` switches it off). Every built-in agent harness (Coddy, Codex, OpenCode, Claude Code, pi, Qwen Code, Antigravity and Devin) receives the question
protocol by default.
Text CLIs can opt in with `transcript_chat: true` in their harness definition.
The console posts `{node, question_id, text}` to
`/api/runs/:id/answer`. Older clients can omit the ID for a single
unanswered question on a waiting node. Each ID accepts one answer.
