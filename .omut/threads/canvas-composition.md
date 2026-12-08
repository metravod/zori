---
status: active
updated: 2026-11-29
by: devin/claude-opus
---
# Composing nodes on the canvas: runners, directories, skills, huskies

**Goal:** Build a node from parts by drag and drop: *who* works (runner = harness + model), *where* (directory) and *what it knows* (skills). Save a composed node as a reusable worker. The YAML config stays the source of truth and stays hand-editable.

**Idea (operator, 2026-11-29):**
1. The base folder comes from the config/settings and flows into the planner and nodes. *Already done:* `default_cwd` in `~/.zori/settings.json` is copied into each new node's `task.cwd` and each planner chat ([thread](console-default-cwd.md)).
2. Each node can change its directory. *Already done:* the **Brief** tab's "Working directory" field.
3. New left-side lists: **directories** (subfolders of the base folder by default, plus hand-added paths) and **skills**. Dragging a runner or a directory onto the canvas creates a node. Dragging a directory, runner or skill onto an existing node changes it, with an animation like today's node creation.
4. A node with runner, directory and skills can be saved as a worker. Name it after the sled-dog metaphor (zori ← inuzori).

**What already exists:** Fleet drag (`fleetDrag`, `DragGhost`, snap to the nearest output) in `web/panels.js`/`web/app.js`; `task.skills` and `flow.skills` in `src/config.rs`; `GET /api/skills` in `src/ui/router.rs`; `~/.zori/fleet.json` holding (harness, model) pairs (`src/fleet.rs`). Missing: any skills UI, a directory-listing endpoint, drop-onto-node.

## Assessment

The idea fits: the node already *is* runner + cwd + skills; the canvas just only exposes the runner. A saved worker is a natural extension of the Fleet's pairs. Decide before building:

1. **Node without a runner.** A directory dropped on empty canvas yields a task with no `harness`, which is an invalid flow. Options: fill a default runner (last used / first fleet entry), or allow an *incomplete* node that is highlighted and blocks Run. Recommended: the incomplete node. A skill dropped on empty canvas creates nothing.
2. **A directory turns off isolation.** An explicit `cwd` beats `workspace: task`. Two parallel nodes on the same folder edit the same files, the same problem as D8. Minimum: a warning on cards that share a folder within one parallel level. Later: tie directory drops to the worktree mode ([thread](worktree-isolation.md)).
3. **Skill resolution.** The project store `zori-skills/` is searched in zori's own cwd, not in `task.cwd`, so a node pointed at another repo misses that repo's skills. Decide whether to also search `task.cwd`. Harness-native skills (`.claude/skills`, `.devin/skills`) are picked up by the agent from its cwd; the Skills list shows zori skills only.
4. **Hotkeys.** `⌥1–9` is almost full. Two new left tabs break the scheme. Options: Huskies as a "Your kennel" section inside Fleet, plus one **Kit** tab with Directories and Skills sections; or two tabs without hotkeys.
5. **Worker in a flow: reference or copy.** Per D11 personal state lives in `~/.zori/` and flows live in the project; `worker: name` would break a flow on another machine. Recommended: dropping a husky copies its fields into the task, optionally recording `from:` for the UI only. Whether a husky stores a directory: make it optional ("reviewer on kimi with the review skill" is universal; "backend in ~/work/api" is project-bound).
6. **Drop onto a live node.** Per D12 the change applies on the next attempt or rerun; a Done node goes `Stale`. Show this on the card.

## Naming

**Harness** is literally a sled dog's harness and is already zori vocabulary. So:
- saved worker (runner + skills + optional folder) = **husky**;
- the library of huskies = **Kennel**, a section in Fleet;
- optional further: a connected set of nodes = *team*, operator = *musher*. Do not rename flow/task; the metaphor is for new entities only.

UI label at first: "Husky · saved worker". Rejected: hunky, plodder, dogsbody (dismissive or unclear).

## Plan

0. **ADR D16:** the compose-from-parts model, copy-on-drop for huskies, skill resolution relative to `task.cwd`, the fate of runner-less nodes.
1. **Generic drag** (`web/panels.js`, `canvas.js`, `app.js`): drag payload `kind: runner | dir | skill | husky`; drop-target highlight on the node under the cursor; drop on a node patches it (replace runner, set dir, append skill de-duplicated); drop on canvas creates a node; "fly into the card" animation; card shows folder and skill chips (check card height `H`).
2. **Skills:** a list section over the existing `/api/skills`; skill chips in Brief (add/remove); the resolution decision from step 0 in `src/skills.rs` with a test.
3. **Directories:** `GET /api/dirs` lists `default_cwd` subfolders one level deep, without dot-dirs, `node_modules`, `target`, with a git/branch marker; pinned paths in `settings.json` (PATCH with the same access check as `default_cwd`). Front end: list, pin/unpin, same-folder parallel warning.
4. **Huskies:** extend the `fleet.json` schema with `name` and optional `skills`, `cwd`, backward-compatible with old files; "Save as husky" in the node panel; Kennel section; drop creates a node with all fields; `fleet::brief` lists huskies so the planner can propose them.
5. **Verification and docs:** Rust tests for the fleet schema and `/api/dirs`, `graph.test.mjs` for node patches, a browser pass, a guide section, omut records.

Steps 1–2 pay off at once with almost no new server code; steps 3 and 4 are independent.

**Open questions for the operator:** allow runner-less nodes? does a husky store a directory? two new tabs or one Kit?

**Next step:** answer the open questions, record D16, start step 1.
