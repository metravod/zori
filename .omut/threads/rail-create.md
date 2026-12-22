---
status: done
updated: 2026-12-22
by: devin/swe-2-1-high
---
# Desktop rail creation buttons

**Goal:** Keep New Pipeline and New Crew equally prominent and centered in either mode.

**Where we got:** Implemented `@designer`'s spec in `web/icons.js`, `web/app.js`, and `web/styles.css` — both buttons always use `type="button"` and `.d-primary.d-create` with `pipelinePlus` and `usersPlus` (18px, stroke 2.0), `margin: 2px 0 14px` and `gap: 8px` on `.crew-new`, centered 40px pills (`13px/620`, `gap: 4px`, `padding: 0 2px` expanded; `width: 100%`, `padding: 0` folded), and removed the obsolete `.crew-new .d-create.btn` override. Added unit + Chromium e2e assertions in `web/desktop-shell.test.mjs` and `web/dialogue-desktop.e2e.mjs`.

**Verified:** `node --test web/*.test.mjs` (82/82), `web/dialogue-desktop.e2e.mjs` (pass), and Playwright visual + geometry pass in both Pipeline and Crew modes at ~226px, 222px, 200px (manual resize minimum), and 68px folded (`centerDeltaX/Y <= 0.02px`, zero overflow, Tab focus ring intact, accessible names `New Pipeline` / `New Crew` preserved). Release re-verification on this tree: `cargo fmt --check`, `clippy -D warnings`, `cargo test --locked` (626+8+23 passed), web units 82/82, `dialogue-desktop.e2e.mjs`, real-server/embedded-assets `crew.e2e.mjs`, `zori 0.8.1`, smoke echo 5/5 and `git diff --check`.

**Release verification:** main CI `50979298167` green; tag Release `50979301497` green on x86_64/aarch64 Linux and macOS plus publish; hand-written release body confirmed on `v0.8.1`; linux x86_64 archive checksum matches `SHA256SUMS`, extracted `zori 0.8.1` passed smoke echo 5/5; tap update `50981907826` committed formula `5d079d5` with all four URLs/digests matching.

**Not verified:** the live console host has not been updated/restarted (installed `zori` still reports 0.8.0; `zori update --check` sees v0.8.1).

**Next step:** Operator/host maintenance only: run `zori update` and restart `zori-ui.service` outside this child session when ready. No code work remains in this thread.
