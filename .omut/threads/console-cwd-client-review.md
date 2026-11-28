---
status: done
updated: 2026-11-28
by: codex/GPT-6
---
# Independent console cwd review

**Goal:** Independently review the client against the settings API, fix client defects, and compare saved graphs to real process directories with temporary A/B folders.

**Where we got:** Fixed client defects in `web/`: duplicate/empty Enter submissions and dismissal during folder save; inert first-boot Cancel; silent settings GET failures; stale task spec after rerun and lost edits on failed rerun; delayed Brief reset erasing fast input; proposal direct launch missing the default cwd; delayed placement leaking into another canvas; compose merge dropping edges from fresh nodes to existing nodes. The cwd helper now preserves the absence of cwd on an old node, even against a proposed cwd.

**Verified:** `cargo test` (224 tests), settings store tests (29), graph (16), Markdown (48), `git diff --check`. The opt-in `web/settings.e2e.mjs` runs real Chrome against a real temporary-home server and a deterministic Python harness reporting `os.getcwd()`. It checks HTTP 400/500, cancellation/reopening, normalized settings after server restart, blocked duplicate/dismiss during pending save, actual Fleet creation and Brief edits, Planner send and proposal placement. Manual nodes execute in A and B; new planner executes in B via flow cwd. Explicit proposal cwd A survives direct launch; absent cwd defaults to B. Draft edit to B and completed-node rerun to A reach the process and attempt metadata. Failed rerun retains the edited field. Explicit Save produces the edited YAML. Browser emits no page errors.

**Legacy verification:** Compose and live-run merges both preserve missing task cwd, task workspace and flow cwd. A real legacy task runs in `<run>/tasks/isolated/work`; `workspace: flow` runs in A; newly placed nodes get B. Effective specs, disk YAML, harness output and attempt `meta.json` agree except for the server defect below.

**Boundary:** Save/open selection, node focus, direct proposal launch and legacy fixture/merge setup are invoked through the production store in the browser, rather than sidebar/card selectors. All subsequent HTTP calls and child processes are real. Legacy compose/live merging is additionally covered in the standalone store suite. The harness emits a deterministic valid proposal; real model/provider behavior is outside this check. The settings GET error and rerun rejection are injected HTTP responses; the settings save 400 and disk-write 500 are real server responses.

**Open — server defect (fixed 2026-11-28, server review):** After graph patch changes `flow_path` to `<run>/flow.yml`, `src/ui/control.rs::rerun` persisted the task override only when `flow_path` lies inside `flows_root`. A subsequent Brief cwd edit B → A really launched in A and `/flow` returned A, but run YAML still said B, and a server restart reloaded B. The rerun persistence gate now also covers the run's own directory, `rerun_fix_persists_to_the_run_owned_flow_file_across_a_restart` pins patch → edit → process cwd → restart. The browser regression's known-discrepancy branch can now require equality.

**Reproduce:** Build with `cargo build`. Install Playwright outside the repo (`npm install --prefix /tmp/zori-cwd-review-tools playwright`), then run `ZORI_PLAYWRIGHT_MODULE=/tmp/zori-cwd-review-tools/node_modules/playwright/index.mjs node web/settings.e2e.mjs`. Optional `ZORI_CHROME` selects Chrome. It prints the temporary artifact root and retains YAML copies, runs, attempt metadata and `evidence.json` there.

**Next step:** Re-run the browser regression with the discrepancy branch tightened to equality.
