---
status: active
updated: 2026-12-21
by: devin/swe-2-1-high
---
# Phone layout for the console

**Goal:** narrow mode (≤768px) for the console reusing `web/` components without altering desktop layout.

**Where we got:** shipped on `main` in **v0.5.0** and extended with Compare analysis (v0.5.1), redesigned transcript/planner/inbox (v0.5.3), six-tab Derby dashboard (v0.5.4), and the mobile console integration in **v0.7.9**. Remaining gap is a real-device pass (iOS Safari safe-area, soft keyboard over sticky composer, focus zoom behavior) over Tailscale.

## Architecture & scope
- `matchMedia('(max-width: 768px)')` sets `S.narrow` and renders `<Phone>` (`web/phone.js`); all rules are scoped under `.phone`, with 44px minimum tap targets and `viewport-fit=cover`.
- Five tabs (`inbox|runs|launch|planner|fleet`), each with its own view stack (`run`, `node`, `analysis`, `derby`) integrated with `history.pushState`/`popstate`.
- **Run screen:** vertical DAG (one row per level, measured SVG path per dependency), **Stop run**, `…` sheet (Rerun stale, Run new, project folder).
- **Node / Compare / Derby:** full-screen views with back crumbs, Chat/Settings/Artifacts node tabs, pinned ASK, split Rerun/Rerun-on-model menu, sticky steer composer.
- **Explicitly out of scope for phone:** cross-run inbox (open run only; operator decision 2026-12-02), canvas editing (drag/wire/⌘K/Timeline/Logs/Artifacts), steer while running (D12).

## Mobile console integration (released in v0.7.9, 2026-12-21)

- Runs excludes Planner chats and retains search, status, graph/list mode and scroll position on return. Incoming wires have separate endpoints and long edges follow the nearer side of the graph.
- Chat retains intermediate agent turns and a distinct stored final output. Settings preserves edits across node tabs and requires a restart for a workspace change. Review, messages and real node artifacts open in drawers.
- Planner keeps the per-chat composer when opening Fleet or history, uses the selected model for a new chat and clears submitted drafts. A launched proposal opens its run.
- The web unit suite and three Chromium e2e scripts pass. Settings exercises in-place versus automatic execution, persisted cwd edits and the hydrated Planner proposal. Browser checks covered 320×812, 375×812, 430×932 and desktop 1440×900 with 26 passed, 0 failed and only physical-device checks untested. A legacy fixture verified Cyrillic output alongside an earlier agent message.
- Main CI (`50728935722`), Release (`50734802020`, four native targets + publish) and tap update (`50736463440`) are green. The linux x86_64 archive checksum matches `SHA256SUMS`, the extracted binary reports `zori 0.7.9`, and echo smoke passed 5/5.
- The pre-existing desktop top bar can overflow with a very long project path. Populated Inbox actions and Compare/Derby were outside the real-build browser matrix. Physical iOS/Android/PWA verification remains open.

## Input focus zoom remediation (2026-12-19, shipped in v0.7.7)
- Branch `zori-run/mobile-input-zoom-1797685372370` addresses the likely iOS Safari auto-zoom root cause: focused `input`/`textarea`/`select` controls whose computed font is below 16px.
- The viewport is unchanged (`initial-scale=1`, no `user-scalable=no`, no hard `maximum-scale=1`). Under `(pointer: coarse)` or `(max-width: 768px)`, textual inputs, textareas and selects receive `font-size: 16px`; non-text input types are excluded, compact orchestration guardrail inputs are explicitly overridden, and desktop/fine-pointer styling is unchanged.
- Coverage: `web/input-zoom.test.mjs` statically pins the viewport and cascade contract; all 13 web suites pass. Headless Chromium computed-style probes verified 12px/11.5px compact desktop controls at 1024px, and 16px input/textarea/select controls at 390px width and under forced coarse-pointer Blink settings at 1024px. No physical iOS Safari device was available here, so real-device verification remains open.

## Verification
- Automated: `web/phone.test.mjs` and headless Chromium at 390×844 across v0.5.0–v0.5.4 (Run vertical DAG, connector buses, 44px targets, Node/Compare/Derby navigation, browser back, resize to 1440px).
- Not verified: physical phone / iOS Safari safe-area insets, soft-keyboard behavior over the sticky composer, and absence of focus auto-zoom in the updated CSS.

**Next step:** run a real-device pass on a phone over Tailscale (`zori ui --bind 100.x.y.z:8787`) covering Inbox, Run, Node steer, Compare and Derby; include safe-area insets, soft keyboard over the sticky composer, and confirmation that focusing composer/form fields no longer auto-zooms.
