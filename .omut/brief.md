---
status: active
updated: 2026-12-07
verified: 2026-12-07
dreamed: 2026-11-25
by: agy/gemini-4-neon-high
---
## Why
Run one task across several CLI coding agents at once so the operator can compare how they handle the same brief without driving several terminals. The design grows from real tasks.

## What it is
Zori is a Rust CLI and an embedded local web console. A YAML flow connects tasks in a DAG. Each task selects a CLI, can select a model, and can pass its output to downstream tasks. See the [README](../README.md) and [usage guide](../docs/guide.md).

## Where it lives
- [Public repository](https://github.com/metravod/zori), default branch main · how: gh repo view metravod/zori · seen 2026-12-03
- [Release v0.5.5](https://github.com/metravod/zori/releases/tag/v0.5.5), four native archives and SHA256SUMS · how: gh release view v0.5.5 --repo metravod/zori · seen 2026-12-07
- [Homebrew formula](https://github.com/metravod/homebrew-tap/blob/main/Formula/zori.rb), version 0.5.5 · how: gh api repos/metravod/homebrew-tap/contents/Formula/zori.rb · seen 2026-12-07

## Now
The Antigravity CLI (`agy`) harness shipped in **v0.5.5** on main (`b2d61b6`, bump `e3ddff4`, tag `v0.5.5`): stdin prompt delivery (`--input-format text`), `--dangerously-skip-permissions` replaceable by `--mode`, `--output-format stream-json` parsing with per-turn step usage and chunked `ASK:` line buffering, `--resume <conversation_id>` preserving `--model`, `agy models` discovery, catalog entry, and `.hz-agy` badge style. CI on main green (fmt, clippy `-D warnings`, 342 lib + 5 CLI tests, 11 web suites); release run green on all four native targets, tap updated, published linux x86_64 archive verified against SHA256SUMS and reports `zori 0.5.5` with `agy` found. [Antigravity harness](threads/agy-harness.md)

The worktree runner and Derby dashboard shipped in **v0.5.4** on main (reviewed `feature/derby` head `8f20bbf`, merged via `release/0.5.4` at `e7bde33`, bump `358c2f1`, tag `v0.5.4`): worktree-by-default arms on a pinned base commit with patch chaining, worktree-internal check execution, deterministic blind dossier with verbatim-quote evidence anchors, a bounded two-round same-session fix gate, and the six-tab Derby dashboard on desktop and phone (no bundler). Full gate green at merge and at the tag: fmt, clippy `-D warnings`, 336 lib + 5 CLI tests, 11 web suites. Release run green on all four native targets, tap updated, published linux x86_64 archive verified against SHA256SUMS and its binary reports `zori 0.5.4`. A live three-arm Codex/Coddy run passed all checks and resolved all 15 judge anchors on desktop and phone; the exact Devin comparison awaits a provider quota reset, and the gitignored-work capture gap is accepted risk (D16). [Integration record](threads/derby.md#integration-verification-on-2026-12-05)

The chat redesign shipped in **v0.5.3** on main (`release/0.5.3` merged at `7e074a5`, tag `v0.5.3`): node transcript, planner chat and UI polish integrated on `feature/chat-redesign` with the cross-family review blockers fixed — composer drafts bound to run/node/question, retry menus inside the viewport, honest clipboard feedback. Full gate green at merge: fmt, clippy, 307+5 Rust tests, 10 web suites, an 83-check headless-Chromium pass at desktop and phone sizes. Release run green on all four targets, tap updated, linux x86_64 binary reports `zori 0.5.3`. [Integration record](threads/console-ui-redesign.md#integration-on-featurechat-redesign-2026-12-04-devinswe-2-high)

Huskies and the Compare husky shipped in **v0.5.1** on main (reviewed `feature/husky` head `81591f6`, merged via `release/0.5.1`; a review fixed a rerun compare-report/fix-budget reset bug — see the thread's Review section, where the non-blocking follow-ups also live). A husky is a named preset (harness + model + cwd + skills + out/args/env + `view`) stored as `huskies` in `~/.zori/fleet.json` and expanded into ordinary task fields at load; a personal preset overrides a built-in. The built-in harness-less `compare` husky replaces the UI-only Compare: its agent maps shared/partial/orphan ideas anchored to verbatim quotes, the server anchors them into source outputs (UTF-16 spans) and nudges unanchored quotes through a bounded same-session fix gate, and the analysis window shows the resolved report on desktop and phone. A live `brief → coddy + devin + opencode → compare` run verified the whole path; codex/claude were account-blocked during the check. [Contract](threads/husky-compare.md) · [Fleet huskies](threads/husky-fleet.md)

The [README](../README.md) pitches the console first: install plus `zori ui`, a graph drawn on the canvas or proposed by the planner, YAML only as an export. Compare and the phone console have their own sections; the Planned section is gone, because both of its promises have shipped. Since 2026-12-03 its header is centered (lowercase `zori▌`, tagline, release/CI/platform/license badges, section links) with the console screenshot (`docs/img/console.png`) on top and the sled-dog art (`docs/img/sled.jpg`) just above License. The planner screenshot is still a commented placeholder, and the GitHub repo description still needs applying by hand.

The phone console has been on main since v0.5.0: narrow-mode shell, tab navigation, inbox cards and full-screen Runs/Launch/Planner/Fleet panels; plus the vertical-DAG Run screen (level rows of the canvas cards, connector bus, Stop run, `…` sheet), the full-screen compare analysis and the Node screen (Transcript/Output/Brief, Stop node/Rerun/Rerun on another model, sticky steer composer). A real-device pass is next. [Mobile console thread](threads/mobile-console.md)

The orchestrator repair for the 2026-12-01 incident shipped in v0.4.7 (the D3/D6 amendments still await operator confirmation): per-node claims and honest `Queued`/`Supervising`/`Waiting` states replaced the serializing `op_lock`, attempt spans open only after a real spawn, graceful shutdown stops being mis-accounted as a failed attempt, interrupted nodes reload as rerunnable `Stale`, and fresh retries keep operator clarifications. [Stale-status thread](threads/stale-status-after-dead-attempt.md) · [clarifications thread](threads/operator-clarifications-on-retry.md)

Claude Code, pi and Qwen Code are built into main with model selection, streamed replies and session resume. A live Claude Code smoke on the merged code verified `ASK`, session resume and downstream output. The pi and Qwen Code branch reviews exercised their CLIs with local model stubs. [Harness verification](threads/harness-verification.md)

CI gates every push to main and every PR: `cargo fmt --check`, clippy `-D warnings`, `cargo test` and the web unit suites — a regression surfaces before a release tag, not at it. [CI workflow](../.github/workflows/ci.yml)

`zori update` self-updates non-Homebrew installs: latest tag from the GitHub API, archive verified against `SHA256SUMS`, staged `--version` smoke test, atomic rename over the exe; brew-managed exes (resolve into `Cellar/`) are told to `brew upgrade`. `--check` reports only, `--force` reinstalls. Shipped in [v0.4.3](https://github.com/metravod/zori/releases/tag/v0.4.3) — the local install was updated to it by hand (archive verified against SHA256SUMS); future upgrades go through the command itself. The console's version chip has offered the same from the browser since [v0.5.2](https://github.com/metravod/zori/releases/tag/v0.5.2) (· 2026-12-03): a link with ⌃ when a release is out, a click swaps the binary and restarts in place, the page reloads. [Console self-update thread](threads/console-self-update.md)

The console can stop a run or a single node: `POST /api/runs/:id/stop` bumps a stop-epoch and fires per-node flags; in-flight attempts kill their process group and settle `Stopped` keeping the session handle (steer resumes it), pending nodes settle `Stopped` without spawning. Verified: clippy clean, all tests green, live e2e through `zori ui`. [Stop thread](threads/stop-run-button.md)

Print-mode cards show live activity while stdout is quiet. The runner polls Coddy's session store for transcript growth. [v0.4.4](https://github.com/metravod/zori/releases/tag/v0.4.4) adds the live event count and last tool for Devin. Streaming Coddy turns into chat is planned. [Coddy live activity thread](threads/coddy-live-activity.md)

The console now persists the personal project folder across restarts and uses it for new nodes and planner chats. First-boot asks for a folder; the top bar shows it and opens a picker on click. Each node's **Brief** tab exposes its working directory; existing nodes keep theirs when the default changes. Independent Chrome/server/harness review verified A/B process paths and legacy workspace rules; client defects were fixed. An independent server review then fixed the corrupt-settings brick (GET degrades, PATCH rebuilds) and the rerun persistence defect for run-owned graphs; both have Rust regressions. [Project folder verification](threads/console-default-cwd.md)

The [planner catalog](../docs/guide.md#planner-catalog) reads account quotas for Codex. Coddy's provider usage endpoint is a candidate for extending coverage.

The Fleet editor is back in the console source for v0.4.1 and opens from Planner. [Fleet editor verification](threads/fleet-editor.md)

The canvas no longer shows output-size labels on selected dependencies. [Operator clarifications on retry](threads/operator-clarifications-on-retry.md) are deferred.

[v0.4.0](https://github.com/metravod/zori/releases/tag/v0.4.0) shipped the coddy live cards and the console project folder with per-node working directories. The release run went green on all four targets only after a Linux-only mtime-tie defect was fixed (the first tag push failed the Linux builds); all four archives matched SHA256SUMS, and Homebrew installed 0.4.0. [Live activity thread](threads/coddy-live-activity.md) · [project folder verification](threads/console-default-cwd.md)

[v0.3.1](https://github.com/metravod/zori/releases/tag/v0.3.1) shipped the themed timeline filters and Brief `optional` switch. All four archives matched SHA256SUMS, and Homebrew installed 0.3.1. [Browser and release verification](threads/checkbox-theme-restyle.md)
Release history and the checks behind each feature are in the [log](log.md).
**2026-12-02:** [v0.4.7](https://github.com/metravod/zori/releases/tag/v0.4.7) shipped the orchestrator scheduler+recovery repair and the console-first README. The first tag push failed on the runners' new clippy 1.100.0 (`type_complexity`); the fix was merged and the unpublished tag moved — the rerun went green on all four targets, every archive matched SHA256SUMS and the linux x86_64 binary reports `zori 0.4.7`. The Homebrew formula updates on the tap's daily run.
**2026-12-01:** [v0.4.6](https://github.com/metravod/zori/releases/tag/v0.4.6) shipped the Claude Code, pi and Qwen Code harnesses. All four builds passed and every archive matched SHA256SUMS. The Homebrew formula updates on the tap's daily run.
**2026-12-01:** v0.4.5 sets Coddy's `--permission-mode bypass` on first runs and follow-ups under D15. Tasks can set `ask` or `accept_edits`. Codex uses `-s danger-full-access` and resumes with the stored policy. OpenCode carries `--auto` across turns, and Devin gets `--permission-mode dangerous --respect-workspace-trust false` from the personal store. [Harness permissions](../docs/guide.md#model-selection-differs-per-cli--read-this)
**Verified 2026-11-26:** F1 (D13) is merged into main: the CLI and console drive `TrackedRun` and share its watchdog, questions and process spawn path; `zori run` retries, nudges and answers `ASK:` on a TTY, unattended with redirected stdin. Live coddy+opencode fan-out/join gave the same result under `zori run` and the console. [F1 verification](threads/f1-one-engine.md)
**2026-11-26:** F2 is merged too: `src/runner/` (10 modules) and `src/ui/` (9 modules) split off their former 4931/3034-line files as a verified pure move. [review](threads/code-review-2026-11-24.md)
**2026-11-26:** The embedded console now uses the live run API for its canvas, comparison, inbox and timeline. [Guide](../docs/guide.md)
**Verified 2026-11-25:** v0.2.4 released (OpenCode `--auto`; v0.2.3 brought codex `danger-full-access`): [release run](https://github.com/metravod/zori/actions/runs/45686074730) green on all four targets, all archives match SHA256SUMS, the macOS arm64 archive reports `zori 0.2.4`; after the [tap update](https://github.com/metravod/homebrew-tap/actions/runs/45687587060) `brew upgrade` installed 0.2.4. Earlier releases passed the same bar.
**Verified 2026-11-22:** harnesses resolve built-in → `~/.zori/harnesses.yml` → a flow's `harnesses:` block everywhere (CLI listings, console picker, Fleet, planner brief); the ⚓ Fleet stores harness/model pairs in `~/.zori/fleet.json`; workflow skills live in `~/.zori/skills/` (D10, D11). See the [guide](../docs/guide.md#adding-a-harness-the-personal-store).
**Verified 2026-11-22:** planner chats run in the chosen project folder and proposals merge onto a live canvas (layered tests, no live browser session). See [combined verification](threads/planner-canvas-verification.md).
**Not verified:** full interactive planner-to-run coverage with real agents. See [console verification](threads/console-verification.md).
**Fixed defect, shipped in v0.4.7:** stopping `zori ui` mid-attempt counted as a failure, started a retry and left `state.json` non-terminal — resolved via `integration/orchestrator-scheduler-recovery`, now on main. See the [thread](threads/stale-status-after-dead-attempt.md).

## Next
- Smoke-test pi and Qwen Code through `zori` with configured providers after installing any missing CLI. Verify model discovery, a first turn and console steering. [Harness verification](threads/harness-verification.md)
- Compose nodes on the canvas from runner, directory and skills; save them as huskies. Plan and open questions in the [thread](threads/canvas-composition.md).
- Redo F4 (history comments) and the remaining review work on main. [Follow-ups](threads/one-engine-followups.md)
- Add a switch for agents' permission mode (D15) at the personal, flow, and task levels. Map it to each CLI's own flag.
- Validate the planner proposal and rerun interactions in a browser with installed agents.
- Repeat the Devin comparison after quota resets and independently review the integrated [Derby branch](threads/derby.md#review).
