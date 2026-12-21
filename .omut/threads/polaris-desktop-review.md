---
status: done
updated: 2026-12-21
by: devin/swe-2-1-high
---
# Polaris desktop review remediation

**Goal:** keep the uncommitted Polaris branding/dialogue/proposal redesign merge-ready by closing the independent review findings without committing in the remediation session.

**Where we got:** all substantive review findings are applied in the working tree. Native modal dialogs suppress global keyboard shortcuts; the planner model listbox scrolls the active option into view, supports typeahead and moves Tab in composer order; the proposal agent picker is fixed-positioned and clamped inside its scroll host; compact RunHeader actions become icon-only and the overlay inspector is dialog-like with an inert background, focus capture/restore and Escape dismissal; post-placement inline harness/model editing is locked with explanatory copy; stale `permission_mode` clears even for an empty mode list; auth/checking screens use the Zori emblem. The 120px Workspace reference surface was intentionally not recreated because the production app has no corresponding workspace dialog/surface.

**Verified:** `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings` (exit 0, only the pre-existing `tower-http` manifest warning); `cargo test --locked` (592 lib passed + 1 ignored, 8/9 ACP with the live probe ignored, 22/22 CLI); all 20 `web/*.test.mjs` suites (610 named cases plus the aggregate husky validation); all four Chromium E2E scripts; `node --check` for web JS/MJS; `git diff --check`. Browser regressions cover real zymi keyboard ownership, a 24-model overflowing dropdown, proposal-popover clipping/repositioning, worst-case compact header actions at 1240/1024px, overlay inspector focus/inert/Escape behavior, post-placement edit locking, empty permission-mode cleanup, server-side edited-flow validation/boot, and 375/430px phone layouts.

**Not verified:** physical iPhone installed-PWA/home-screen behavior, real-provider planner behavior, Firefox and Safari.

**Released in v0.7.11 (2026-12-21):** integrated on `main` (`7e07b31` + `04ad7d1`, tag `v0.7.11`). Main CI (`50835874073`), Release (`50835873992`, four native targets + publish + `SHA256SUMS`) and Homebrew tap update (`50839892695`, commit `e328d94`) are green; linux x86_64 archive checksum matches, extracted binary reports `zori 0.7.11`, and `examples/smoke-echo.yml` passed 5/5.

**Next step:** done (shipped in `v0.7.11`); physical iOS/Android/PWA verification stays tracked in [mobile-console.md](mobile-console.md).
