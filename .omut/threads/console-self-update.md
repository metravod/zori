---
status: done
updated: 2026-12-03
by: opencode/glm-5.4
---
# Console self-update: the version chip

**Goal:** Show zori's version in the console and let an update happen from the browser. When GitHub has a newer release, the version lights up as a link with an up-chevron; a click installs it and restarts the console in place, and the page reloads into the new version.

**Where we got:** Implemented, committed on main (`92a8e23`) and released as [v0.5.2](https://github.com/metravod/zori/releases/tag/v0.5.2) on 2026-12-03: the release run green on all four targets, the tap's formula on v0.5.2 with matching digests, the published linux x86_64 archive verified (checksum, `--version`, echo smoke flow, `GET /api/version`). Server: `GET /api/version` — a release check against GitHub runs in the background, is cached for 10 minutes and answers `phase` as idle / checking / downloading / installing / restarting; `POST /api/update` — 202 at once, `zori update`'s download, `SHA256SUMS` check and atomic swap run on a worker thread, then the console drains as on Ctrl-C and `exec`s the new binary with the same pid, arguments, environment and port (the exe path is the one resolved before the swap: on Linux `current_exe()` reads `(deleted)` afterwards). `src/update.rs` exposes `running` / `check` / `apply` for it and the CLI output is unchanged. Web: `web/version.js` chip in the top bar and the phone top bar, busy stages, a confirm step only when agents run or drafts sit on the canvas; `store.applyUpdate` probes through the restart gap and reloads. Homebrew installs link to the release instead of swapping. → [version.rs](../../src/ui/version.rs), [update.rs](../../src/update.rs), [version.js](../../web/version.js), [guide](../../docs/guide.md#steer-it-live-zori-ui)

**Verified:** fmt, clippy `-D warnings`, 305 lib + 5 CLI tests (6 new in `ui::version`, 3 in `update`), 7 web suites (new `web/version.test.mjs`, 35 cases). Live on linux x86_64: a 0.5.0 build of this tree updated itself to the official v0.5.1 — same pid before and after the swap, port rebound in under a second; headless Chromium at 1400×900 and 390×800: link → one click → downloading / installing / restarting → the page reloaded; the confirm step with a draft, closed by Cancel or a tap outside; a second POST → 409; GitHub unreachable (dead proxy) → idle with the error and no restart; foreign Origin → 403, bad Host → 400. A re-run of the e2e caught a regression in the folded exit path of `router::start` (re-polling the finished server future panicked with "async fn resumed after completion") — fixed: only a server that is still running gets the bounded drain.

**Not verified:** macOS and arm64 (the `exec` and the swap over a running binary), a reload into a build that has the chip (the e2e reloaded into the official 0.5.1, which predates it — covered by unit tests only), the phone path on a real device.

**Open:** macOS and arm64 were built and smoke-tested by CI but the swap and the `exec` were not driven there; a reload into a build that has the chip has not been seen live (unit tests only) — the first release after v0.5.2 will show it.

**Next step:** When v0.5.3 or later is out, click the chip in a v0.5.2 console on macOS and on Linux and watch the swap; record it here, then close.
