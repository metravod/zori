---
status: done
updated: 2026-12-08
by: agy/gemini-4-neon-medium
branch: feature/derby
---
# Worktrees by default and the Derby husky

**Goal:** run Git tasks in isolated pinned-base worktrees by default, chain upstream patches downstream, run objective `check:` commands inside each arm's worktree, blind-judge competing coding arms with verbatim evidence anchors, and display results in a six-tab Derby dashboard on desktop and phone.

**Where we got:** shipped in **v0.5.4** on `main` (runner `1fc9499`, server `2632cd3`, UI `fca386d`, merged via `release/0.5.4` at `e7bde33`, tag `v0.5.4`). Full user docs live in [docs/guide.md](../../docs/guide.md#judge-implementations-with-derby); full pre-merge contract is in git history (`bc03ef1:.omut/threads/derby.md`).

## Shipped design
- **Worktrees & metrics (`src/runner/worktree.rs`, `src/artifacts.rs`, `src/state.rs`):** automatic worktree isolation in Git repos off a pinned `HEAD` in `manifest.json`; upstream patches apply in `depends_on` order; accepted results write `result.patch`, `result.json`, and branch `zori/<run-id>/<task>`. `nodes[<id>].metrics` tracks wall time, attempts, nudges, retries, ASK count, tokens and USD cost where reported.
- **Derby server (`src/derby.rs`, `src/ui/derby.rs`, `skills/zori-derby.md`):** built-in harness-less `derby` husky; executes `check:` in each arm's worktree before judge spawn; builds a deterministic blind dossier (arm IDs/harnesses/models/skills redacted); anchors verdict hunks and verbatim quotes; runs a bounded two-round same-session repair gate; exposes `GET /api/runs/:id/derby/:node` plus patch/check parts and `as=compare` synthesis.
- **Dashboard UI (`web/derby.js`, `web/phone.js`):** six-tab Derby dashboard on desktop and phone (no bundler, D14), diff heatmaps, check logs, verbatim evidence navigation, copy-paste apply commands, and Text compare handoff.

## Integration verification on 2026-12-05
- **Live substitute lineup (`Interval-20fallback-1796489526511`):** two Codex `gpt-6.2-sol` arms (differing only by `edge-cases` skill) + Coddy `neuraldeep/qwen3.8-27b` → Codex Derby judge. All three arms ran isolated worktrees from base `7f864e5`, passed `python3 -m unittest -v`, produced blind prompts with zero leaks, settled `ok` with 15 resolved anchors (0 repairs), and reproduced exact branch trees via dashboard apply commands.
- **Independent review (`feature/derby`, 2026-12-05):** fixed phone stack dedupe (`f86ef78`). Operator accepted the gitignored-work capture gap as [D16](../decisions.md).
- **CI:** `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, 336 lib + 5 CLI tests, 11 web suites, plus Chromium walk at 1440×900 and 390×844.

## Follow-ups
- Repeat the exact Devin/Devin/Codex lineup smoke once Devin weekly quota resets.
- Post-merge minor from review: failed base pin is cached for the run's lifetime (M1).
