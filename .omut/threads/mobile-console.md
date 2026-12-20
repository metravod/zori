---
status: active
updated: 2026-12-19
by: devin/swe-2-1-medium
---
# Phone layout for the console

**Goal:** narrow mode (≤768px) for the console reusing `web/` components without altering desktop layout.

**Where we got:** shipped on `main` in **v0.5.0** and extended with Compare analysis (v0.5.1), redesigned transcript/planner/inbox (v0.5.3), and six-tab Derby dashboard (v0.5.4). Remaining gap is a real-device pass (iOS Safari safe-area, soft keyboard over sticky composer, focus zoom behavior) over Tailscale.

## Architecture & scope
- `matchMedia('(max-width: 768px)')` sets `S.narrow` and renders `<Phone>` (`web/phone.js`); all rules are scoped under `.phone`, with 44px minimum tap targets and `viewport-fit=cover`.
- Five tabs (`inbox|runs|launch|planner|fleet`), each with its own view stack (`run`, `node`, `analysis`, `derby`) integrated with `history.pushState`/`popstate`.
- **Run screen:** vertical DAG (one flex row per level, CSS connector bus), **Stop run**, `…` sheet (Rerun stale, Run new, project folder).
- **Node / Compare / Derby:** full-screen views with back crumbs, Transcript/Output/Brief tabs, pinned ASK, split Rerun/Rerun-on-model menu, sticky steer composer.
- **Explicitly out of scope for phone:** cross-run inbox (open run only; operator decision 2026-12-02), canvas editing (drag/wire/⌘K/Timeline/Logs/Artifacts), exact per-edge wires on vertical DAG, steer while running (D12).

## Input focus zoom remediation (2026-12-19, pending integration)
- Branch `zori-run/mobile-input-zoom-1797685372370` addresses the likely iOS Safari auto-zoom root cause: focused `input`/`textarea`/`select` controls whose computed font is below 16px.
- The viewport is unchanged (`initial-scale=1`, no `user-scalable=no`, no hard `maximum-scale=1`). Under `(pointer: coarse)` or `(max-width: 768px)`, textual inputs, textareas and selects receive `font-size: 16px`; non-text input types are excluded, compact orchestration guardrail inputs are explicitly overridden, and desktop/fine-pointer styling is unchanged.
- Coverage: `web/input-zoom.test.mjs` statically pins the viewport and cascade contract; all 13 web suites pass. Headless Chromium computed-style probes verified 12px/11.5px compact desktop controls at 1024px, and 16px input/textarea/select controls at 390px width and under forced coarse-pointer Blink settings at 1024px. No physical iOS Safari device was available here, so real-device verification remains open.

## Verification
- Automated: `web/phone.test.mjs` and headless Chromium at 390×844 across v0.5.0–v0.5.4 (Run vertical DAG, connector buses, 44px targets, Node/Compare/Derby navigation, browser back, resize to 1440px).
- Not verified: physical phone / iOS Safari safe-area insets, soft-keyboard behavior over the sticky composer, and absence of focus auto-zoom in the updated CSS.

**Next step:** run a real-device pass on a phone over Tailscale (`zori ui --bind 100.x.y.z:8787`) covering Inbox, Run, Node steer, Compare and Derby; include safe-area insets, soft keyboard over the sticky composer, and confirmation that focusing composer/form fields no longer auto-zooms.
