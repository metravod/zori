---
status: done
updated: 2026-12-22
by: agy/gemini-4-neon-high
---
# ASK dialogue

**Goal:** Make the question, options and full-width answer composer readable and usable in Team Chat, NodePanel and Inbox.

**Where we got:** Implemented [Polaris spec](../../docs/design/ask-dialogue.md) across `web/node-transcript.js`, `web/crew.js`, `web/panels.js`, `web/phone.js`, and `web/styles.css`, and updated `web/crew.e2e.mjs`, `web/crew.test.mjs`, `web/dialogue-css.test.mjs`, and `web/node-transcript.test.mjs`:
- Unified 14px-radius Polaris amber `.ask-card` (`padding: 12px`, `gap: 10px`); `.ask-inline` grows naturally with no inner scrollbar in Team Chat and Inbox, while `.ask-pin` retains `max-height: 34%` (desktop) / `32dvh` (phone) strictly in NodePanel.
- Replaced the single-line `reply…` input with a full-width auto-growing `.ask-reply` capsule (`textarea` 14px desktop / 16px phone, `Answer to <name>`, bottom-aligned 38px/44px amber `Send answer` button, Enter newline / Ctrl+⌘+Enter submit, IME `isComposing` guard, whitespace-disabled send, error draft retention, shared busy lock with option chips).
- Desktop options wrap (`min-height: 34px`, 13px sans); phone options stack full-width (`min-height: 44px`); phone Inbox preserves `Answer…` collapse/expand with draft retention when options exist and shows Reply immediately when none exist; `.ask-reply` added to `usePhoneKeyboard`.

**Verified:** `node --test web/*.test.mjs` (83/83), `web/node-transcript.e2e.mjs`, `web/dialogue-phone.e2e.mjs`, `web/dialogue-desktop.e2e.mjs`, plus Chromium acceptance + visual screenshot pass across Team Chat, NodePanel, and Inbox on desktop (`1280×800`) and phone (`390×844`) (`art-60`, `art-61`).

**Also verified during integration:** backend ran real-server/browser `web/crew.e2e.mjs` on the final embedded binary as part of the combined tree (`art-93`); @release reran it green for v0.8.2. Physical iOS/Android checks remain open in the mobile threads.

**Next step:** None for this implementation; it is included in the v0.8.2 release candidate.
