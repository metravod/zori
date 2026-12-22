# Contributing to zori

Thanks for helping. This page covers everything needed to change zori: setting
up, building, testing the way CI does, the conventions the codebase relies on,
and how changes get in. For a map of the code, read
[docs/architecture.md](docs/architecture.md) first.

## Prerequisites

* **Rust, stable toolchain** with `rustfmt` and `clippy`
  (`rustup component add rustfmt clippy`). CI always uses the latest stable.
* **Git** (zori's worktree features and tests drive real Git).
* **Node.js** to run the web unit tests (22.x is known to work). The console
  itself has no npm dependencies and no build step.
* Optional: any agent CLIs you want to test against live (Codex, Claude Code,
  OpenCode, Coddy, pi, Qwen Code, Antigravity, Devin). The test suite does not
  need them: it uses the `echo` harness, recorded fixtures and fake harnesses.
* Optional: Playwright and a Chromium for the browser end-to-end tests.

macOS and Linux (arm64 and x86_64) are the supported platforms.

## Build and run

```sh
git clone https://github.com/metravod/zori && cd zori
cargo build
cargo run -- run examples/smoke-echo.yml   # offline DAG smoke test, no tokens spent
cargo run -- ui                            # the console at http://127.0.0.1:8787
```

`cargo install --path .` puts a local build on your `PATH`.

**Front-end work.** Web assets are embedded in the binary at compile time. To
iterate on `web/` without rebuilding, serve the files from disk:

```sh
ZORI_WEB_DIR=web cargo run -- ui
```

Reload the browser to pick up changes. A new file under `web/` must also be
registered in `WEB_FILES` in `src/ui/router.rs`. Without that it works with
`ZORI_WEB_DIR` but 404s in a release build.

**Keep your runs out of the way.** Point `--runs-root` (or `ZORI_RUNS_ROOT` for
`zori run`) and `--flows-root` at a scratch directory when you experiment, so
test runs do not mix with real ones. Never commit `zori-runs/`, `zori-flows/` or
`target/` (they are gitignored).

## Tests and the CI gates

CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) runs on every push
to `main` and on every pull request. Run the same gates before you push:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
for suite in web/*.test.mjs; do node "$suite"; done
```

* **Rust unit tests** live next to the code (`#[cfg(test)]` modules and
  `src/**/tests.rs`, `src/ui/ui_tests.rs`, `src/runner/tracked_tests.rs`).
  Worktree, capture, Crew and GC tests drive real Git in temporary
  directories.
* **Integration tests** in `tests/`: `cli.rs` runs the built binary and
  `acp.rs` checks the ACP client against fixtures. `tests/fixtures/` holds
  recorded harness streams (`agy-stream.jsonl`, `qwen-stream.jsonl`, `pi/`,
  `acp/`, …) and fake harnesses such as `fake-crew-harness.sh`.
* **Web unit tests** (`web/*.test.mjs`) are plain Node scripts. Each one
  exits non-zero on failure.
* **Browser end-to-end tests** (`web/*.e2e.mjs`) are opt-in and not part of
  CI. They start a real `zori` server (built with `cargo build`, found via
  `CARGO_TARGET_DIR` or `target/`) without `ZORI_WEB_DIR`, so they also check
  the embedded assets:

  ```sh
  cargo build
  ZORI_PLAYWRIGHT_MODULE=/path/to/node_modules/playwright/index.mjs node web/crew.e2e.mjs
  ```

  `ZORI_CHROME` can point at a specific Chrome or Chromium executable. Run the
  e2e suites that cover the area you changed (`crew`, `dialogue-desktop`,
  `dialogue-phone`, `node-transcript`, `settings`).

**Shared Cargo target directories.** If your machine uses one shared
`CARGO_TARGET_DIR` for several checkouts or worktrees, `cargo test` can pick up
a stale test binary. When results look suspicious, use a per-checkout
`CARGO_TARGET_DIR` and check `cargo test -- --list`.

**Testing against real agents.** Unit tests never call a model. When you change
a harness connector, also run a small live flow (for example
`examples/smoke-real-coddy.yml` or `examples/smoke-real-opencode.yml`, or a
two-node flow on the harness you touched). Record a representative stream
under `tests/fixtures/` so the parser stays covered without a live CLI.

## Conventions

**Rust**

* `cargo fmt` formatting and a clean `clippy -D warnings` are required.
* Errors use `anyhow` with context (`.context(...)` / `with_context`). Keep
  error handling at sensible boundaries rather than on every line.
* **Backward compatibility of files on disk is a feature.** Flows, `state.json`,
  `manifest.json`, the activity journals and `~/.zori/*` files written by older
  versions must keep loading. New fields are
  `#[serde(default, skip_serializing_if = …)]`. When an old layout needs
  migrating, migrate it on load and add a fixture test for the legacy shape.
* One execution engine: `zori run` and `zori ui` share `TrackedRun` and
  `ExecutionCore`. Do not add a separate code path for one front end.
* Paths inside a run directory are owned by `src/artifacts.rs`. Add new ones
  there, not ad hoc.
* Zori must never touch the user's Git index, branches or working tree except
  through an explicit operator action. Git plumbing on shared checkouts uses a
  temporary `GIT_INDEX_FILE` and disables hooks (see `src/crew/diff.rs`).
* Agent-facing endpoints are scoped (`src/control.rs`). Operator-only
  mutations must stay forbidden to `zori_node_*` tokens, even with auth off.

**Web console** (D14 in [.omut/decisions.md](.omut/decisions.md))

* Native ES modules with Preact + htm from `web/vendor/`, no bundler and no npm
  dependencies. The canvas is hand-written.
* The desktop and phone layouts share state in `store.js`. Check both when you
  change shared components.

**Comments.** Explain *why*, not *what*. Many modules carry decision
references (`D13`, `§6.2`, review finding ids). Keep them accurate when you
change the code they describe.

## Documentation

User-visible behavior changes go into the docs in the same pull request:

* the matching page in [`docs/`](docs/README.md) (one topic per page; see the
  index);
* [`docs/flows.md`](docs/flows.md) **and** the built-in
  [`skills/zori-config.md`](skills/zori-config.md) for any flow schema change.
  The planner relies on that skill to produce valid YAML;
* `README.md` only for headline features. Keep it short;
* for a release that deserves a written changelog, `docs/release-notes/<tag>.md`
  (see [Releasing](docs/releases.md)).

## Design decisions

Small changes need no ceremony. For a change that alters architecture, on-disk
formats, security boundaries or the operator's mental model:

1. write a short ADR under [`docs/design/`](docs/design/) (context, decision,
   rejected alternatives, migration, test plan);
2. add a line to [`.omut/decisions.md`](.omut/decisions.md) (`Dn [status date]
   decision → link`);
3. discuss it in the pull request before implementing large parts.

## Project meta (`.omut/`)

`.omut/` records why the project exists, its current state
(`brief.md`), the decision log, the work log (`log.md`) and unfinished threads
(`threads/`). AI agents working in this repo follow the rules in
[`AGENTS.md`](AGENTS.md) / [`.omut/README.md`](.omut/README.md): read the brief
first, and when a piece of work is done add a log line, update "Now" in the
brief and leave a thread for anything unfinished. Human contributors are welcome
to do the same for larger work. `.omut/local/` is machine-local and never
committed.

## Pull requests

* Branch from `main`, keep each pull request focused, and make sure the CI
  gates pass locally.
* Describe what changed and why, and how you verified it: the tests you ran,
  and live harnesses or browser checks where relevant.
* Commit messages are short imperative summaries, for example
  `Add commit-aware Crew diff attribution`.
* Releases are cut by maintainers ([docs/releases.md](docs/releases.md)).

Security issues: do not open a public issue. Follow [SECURITY.md](SECURITY.md).

By contributing you agree that your contributions are licensed under the
project's [MIT license](LICENSE).
