---
status: done
updated: 2026-12-08
by: agy/gemini-4-neon-medium
branch: feature/husky
---
# Fleet Huskies and the Compare husky

**Goal:** add named reusable task presets (**Huskies**) in `~/.zori/fleet.json` and replace the UI-only sibling Compare with a built-in harness-less **compare** husky whose agent maps shared/partial/orphan ideas anchored to verbatim quotes in source outputs.

**Where we got:** shipped in **v0.5.1** on `main` (head `81591f6`, merged via `release/0.5.1`, tag `v0.5.1`). Full pre-merge contract is in git history (`bc03ef1:.omut/threads/husky-compare.md`).

## Shipped design
- **Fleet huskies (`src/husky.rs`, `src/fleet.rs`, `web/husky.js`):** presets carry harness, model, cwd, skills, out/args/env and `view`, stored under `huskies` in `~/.zori/fleet.json` (backward-compatible PUT) and expanded into ordinary task fields at load; personal presets override built-ins. Dropping a harness-less husky opens a Fleet harness picker and auto-wires selected nodes.
- **Compare server (`src/compare.rs`, `src/ui/compare.rs`, `skills/zori-compare.md`):** parses structured comparison blocks, anchors quotes into source outputs (exact/fuzzy with UTF-16 spans), nudges unanchored quotes through a bounded same-session repair gate (never fails the node), and serves `GET /api/runs/:id/compare/:node`.
- **Analysis UI (`web/compare.js`, `web/phone.js`):** full-screen analysis window on desktop and phone with grouped ideas (shared/partial/orphan), stacked source panes scrolling to highlighted quotes, and selection-based **Ask** steering in the compare agent's session.

## Verification & review
- **Live smoke (`zori ui`):** `brief(echo) → coddy + devin + opencode → compare(coddy)` produced a 15-idea report (6 shared, 1 partial, 8 orphans) with all quotes anchored `exact`; verified at 1440×900 and 390×844. Echo-driven compare exercised the bounded repair gate.
- **Independent review (`63a3274`):** fixed a rerun bug in `reset_node` (must drop `compare` mark and clear `turns` on compare-view nodes so reruns reset the fix budget and do not serve stale reports), with regression test `rerun_of_a_compare_node_resets_the_fix_budget_and_transcript`. CI green: 296 lib + 5 CLI tests, all 6 web suites.

## Non-blocking follow-ups
- **Optional-dep mismatch (§2.5):** `source_ids` excludes a failed/empty optional dep while `render_prompt` still feeds a `# <id>` placeholder section, which can spend repair rounds if the agent lists it.
- **`web/compare.js` `else closeAnalysis()`:** watch for transient `s.snap == null` right after `openRun`.
- **Minor nits:** attribution regex `/ (analysis|chat)$/` on node ids ending in `" analysis"`; ideas with no quotes dropped by `byKey`; phone `applyBack` keying off `S.analysis.idea`.
