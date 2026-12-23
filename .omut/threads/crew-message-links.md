---
status: done
updated: 2026-12-23
by: agy/gemini-4-neon-high
---
# Crew message links on the canvas

**Goal:** Show who sent each Crew message to whom with a short-lived arrow and highlight the same route from chat history.

**Where we got:** Implemented [UI proposal](../../docs/design/crew-message-links.md) across `web/graph.js`, `web/store.js`, `web/canvas.js`, `web/crew.js`, and `web/styles.css`, with unit and E2E regressions in `web/graph.test.mjs`, `web/crew.test.mjs`, and `web/crew.e2e.mjs`; committed as `557e1c4` and shipped in v0.8.3 (`41e0c05`):
- Click-through `<svg class="crew-links">` rendered under Crew cards inside `.world` (preserves `svg.edges` count = 0 for Crew) following card drag, zoom, and pan.
- `crewLinkPath` anchors on card perimeters and separates opposing `A→B` / `B→A` links along symmetric arcs.
- Live links driven by new `CrewMessage.seq` (450ms traveling dot, 4000ms lifetime with final 350ms fade-out, one arrow per directed pair with timer/dot refresh, initial history load without replay, stale post-reconnect messages skipped, invocation updates ignored, run switch resets state, `prefers-reduced-motion` static display on same 4s timer).
- Desktop Team Chat hover on messages and keyboard focus (`tabIndex=0`) on `.crew-route` preview exact message arrows and `.crew-linked` participant outlines while dimming live arrows and leaving canvas position/selection untouched; system messages skipped, operator/deleted-member routes outline only existing member cards; phone keeps plain text routes.

**Verified:** `node --test web/*.test.mjs` (86/86, including `graph` 70 cases and `crew` 16 cases), `web/node-transcript.e2e.mjs`, `web/dialogue-phone.e2e.mjs`, `web/dialogue-desktop.e2e.mjs`, plus Chromium acceptance + visual screenshot pass covering multi-target live links, queued recipients, opposing arcs, repeated pair refresh, card drag tracking, history hover/focus preview, 4s expiry, reconnect stale-message filtering, run switch cleanup, and `prefers-reduced-motion: reduce` (`art-133`, `art-134`).

**QA closure:** real-server `web/crew.e2e.mjs` against a freshly rebuilt isolated binary passed 12/12 steps with no browser errors, including the hover/focus route-preview regression (`art-141`).
