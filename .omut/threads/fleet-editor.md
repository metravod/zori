---
status: active
updated: 2026-12-01
by: codex/GPT-6
---
# Fleet editor in the graph console

**Goal:** Let an operator configure the model fleet from an empty console and start a planner chat with a saved pair.

**Where we got:** The v0.3.0 console rewrite dropped the Fleet dialog while keeping `PUT /api/fleet` and the planner's fleet-backed selection. The Fleet panel now has an editor, and Planner can open it. Saving updates the available planner models immediately.

**Verified:** The web bundle and 64 existing web checks pass. Store and component smoke checks with simulated HTTP cover add, remove, cancel, retry after a failed save, duplicate submission, and Planner falling back to a saved pair when its selected pair is removed.

**Not verified:** Browser execution against a live Zori server. Binding the server is denied in this session.

**Open:** The browser regression now configures the fleet through Planner instead of seeding a saved roster.

**Next step:** Run `web/settings.e2e.mjs` with Playwright and a local Zori server.
