<h1 align="center">zori</h1>

<p align="center">
  <b>From running agents to engineering workflows.</b><br>
  Design, execute, observe and compare AI coding workflows.
</p>

<p align="center">
  <a href="https://github.com/metravod/zori/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/metravod/zori?color=3b82f6&label=release"></a>
  <a href="https://github.com/metravod/zori/actions/workflows/ci.yml"><img alt="build" src="https://img.shields.io/github/actions/workflow/status/metravod/zori/ci.yml?branch=main&label=ci"></a>
  <img alt="platforms" src="https://img.shields.io/badge/macOS%20%7C%20Linux-arm64%20%7C%20x86__64-555">
  <a href="LICENSE"><img alt="license" src="https://img.shields.io/badge/license-MIT-22c55e"></a>
</p>

<p align="center">
  <a href="#start">Start</a> ·
  <a href="#design-the-workflow">Design</a> ·
  <a href="#execute-and-observe">Execute &amp; observe</a> ·
  <a href="#crew-a-team-not-a-graph">Crew</a> ·
  <a href="#compare-and-judge">Compare &amp; judge</a> ·
  <a href="#from-your-phone">Phone</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

<p align="center">
  <img src="docs/img/console.png" alt="The zori console: a six-agent graph mid-run" width="100%">
</p>

zori is a local-first Rust CLI and embedded web console for orchestrating the CLI coding agents you already use — **Codex**, **Claude Code**, **OpenCode**, **Coddy**, **pi**, **Qwen Code**, **Antigravity (`agy`)**, **Devin**, plus any custom CLI via [`~/.zori/harnesses.yml`](docs/harnesses.md#adding-a-harness-the-personal-store). Every agent runs locally under your own accounts and models.

Instead of juggling terminals and copy-pasting between tabs, wire agents into repeatable graphs:

- **Parallel implementation derby** — hand the same spec to several agents in isolated Git worktrees, run your test suite in each, and have a blind judge score the patches.
- **Multi-agent research & review** — fan out an architecture question or code review across different model families and map where they agree and diverge.
- **Staged pipelines** — chain planning, implementation, cross-family review and fixes with outputs and Git patches flowing downstream automatically.
- **Crew** — a standing team with a shared Team Chat: address members by name, let them consult and hand off to each other through structured `zori crew` commands, and come back to the same team tomorrow.
- **Dynamic orchestration** — let a running agent pull in its own formal reviewer and drive a bounded fix loop, or hand a slice of work to a runtime **planner** that writes a subgraph YAML file and commits it atomically with `zori spawn --file` — one Approve/Reject for the whole batch in assisted runs.

### Why not just N terminals?

Running several agents in tmux panes works until they need to coordinate. With plain terminals you end up creating worktrees by hand, copy-pasting outputs from one agent into the next, babysitting stalled or hung runs, re-reading three long reports to figure out where they disagree, and losing track of which prompt produced which patch. zori automates the plumbing — worktree isolation, patch chaining, retries/nudges, question routing, full provenance under `zori-runs/`, and structured Compare/Derby evaluation — while still letting you drop into any agent's live session to steer it.

## Start

```sh
brew install metravod/tap/zori
zori ui
```

That is the whole setup. `zori ui` serves a local console at `http://127.0.0.1:8787`; pick a project folder on first boot and you are on the canvas. Prebuilt macOS and Linux binaries for arm64 and x86_64 are on [GitHub Releases](https://github.com/metravod/zori/releases) — verify the archive against `SHA256SUMS`, drop `zori` on your PATH, and from then on `zori update` upgrades it in place, or the console's version chip does it with one click (Homebrew installs use `brew upgrade metravod/tap/zori`).

Install and sign in to the agent CLIs you want to drive; `zori harnesses` shows which ones are detected. Want to try the DAG mechanics without spending a single token? Run the offline echo workflow:

```sh
zori run examples/smoke-echo.yml
```

[Getting started](docs/getting-started.md) walks through a first real pipeline and a first Crew.

## Design the workflow

- **Visual canvas:** drag a harness·model chip from **Fleet** onto the canvas, write the task's brief, pull a card's **●** onto another card to wire them, and click **Run flow**. An edge carries data: the downstream prompt receives each input's result under `# <id>`, and in a Git repo upstream code changes chain forward as patches.
- **Planner:** skip manual wiring — open **Planner**, describe the job, and let a planner model propose the graph. zori validates the proposal before you see it and launches nothing until you say so: **Place on canvas** to edit it first, or **Run as new run** to launch as proposed.
- **Huskies & skills:** save reusable task presets — harness, model, working directory, skills, args and env — as named **Huskies** in the Fleet and drop them onto any graph.
- **No YAML required:** the fleet, briefs, wiring and working directories all live in the console. zori still saves every graph as a portable flow file, so you can commit one and replay it headlessly with `zori run <flow>.yml`.

## Execute and observe

- **Isolated Git worktrees by default:** in a Git repository, each task gets its own worktree off a pinned base commit so parallel agents never clobber each other. Accepted results are saved as `result.patch` and a `zori/<run-id>/<task>` branch ready to inspect, apply or merge.
- **Live telemetry:** each card shows status, elapsed time, turns, output size, token/cost totals where reported, and the agent's current activity line — including print-mode agents that keep their pipes quiet until the end.
- **Watchdog & human-in-the-loop:** extends a deadline when there is real progress, retries what fails, nudges a stalled reply, and surfaces agent questions in **need you** instead of letting the run hang.
- **Live steering & editable graphs:** open a node to read its transcript or send a follow-up in that agent's own session. A changed answer marks downstream nodes stale, and **Rerun stale** refreshes them. A live run stays editable: add a node and it starts once its inputs are done; wire, unwire or remove anything not currently running.
- **Agent-driven expansion with a veto:** in `assisted` orchestration runs, when an agent requests a reviewer or a whole subgraph, the proposal parks in **Inbox** as a single Approve/Reject card — node ids, harness/husky/model, dependency and review relations, and held downstream nodes — and nothing launches until you approve. `autonomous` commits within your configured budgets. [Dynamic orchestration](docs/orchestration.md)
- **Per-node permission modes:** pick `bypass`, `accept-edits`, `plan` or `default` per flow or per node right in the Brief tab — for example, read-only `plan` for reviewers and `bypass` for implementers.

Every run keeps its prompts, outputs, patches, diffstats and attempt metadata under `zori-runs/` ([Runs on disk](docs/runs.md)).

### Crew: a team, not a graph

When the job is a conversation rather than a pipeline, create a **Crew**: named
members with one **Team Chat**. In Git projects, new Crews default to persistent
per-member worktrees integrated through a Zori-owned trunk, while existing and
non-Git Crews can still share one directory. You write to `@architect`; she asks
`@qa` through `zori crew say --ask`; answers come back as artifacts and messages
you can open, stop or pause. Chains run on a hops budget, cycles are detected,
edits land as `changes.diff`, and the team survives a restart.
[Crew guide](docs/crew.md)

## Compare and judge

### Compare reports

Several agents on one task give you several reports that agree on some points and differ on others. Select those nodes, add the built-in **compare** husky and pick a Fleet model for it. It lands to their right, wired to each one. Its agent maps which ideas every agent had, which only some had, and which only one had. **Open analysis** shows those groups, each idea anchored to a verbatim quote highlighted in the source's output. Select any text and **Ask** to question the compare agent in its own session.

### Judge implementations with Derby

For coding tasks, wire the competing arms to a **derby** husky and give it a test or check command. Each arm works from the same commit in its own Git worktree, zori runs the checks inside each worktree, and a blind judge scores anonymized patches and reports against the check results. **Open derby** reveals the agents, their scores, diffs, check logs and the verbatim evidence behind each score. [Compare and Derby guide](docs/compare-and-derby.md)

## From your phone

Below 768px the console switches to a phone layout. **Inbox** collects the open run's questions, failures and stale nodes as cards you can answer or rerun with one tap. **Runs** shows a run as a vertical graph, one row per level, with **Stop run** at the top. Nodes, Compare analyses and Derby dashboards all open full screen with transcripts, outputs, briefs and a follow-up composer. **Launch**, **Planner** and **Fleet** work there as well. Editing the canvas is still a desktop job.

To reach the console from a phone without a VPN, set a console password (`zori auth set-password`) and put `zori ui --public-url https://zori.example.com --trust-proxy` behind Caddy, Cloudflare Tunnel, or nginx — see [Security and remote access](docs/remote-access.md). On a private encrypted network (Tailscale / WireGuard), bind directly with `zori ui --bind 100.x.y.z:8787 --allow-insecure-http` (with auth enabled, or `--no-auth` to opt out).

## Before you point it at real work

The console binds to loopback (`127.0.0.1`) with no authentication by default for local-first ergonomics, and **refuses to bind non-loopback or accept `--public-url` without auth** unless you pass `--no-auth`. Before exposing it over the internet, run `zori auth set-password` and front it with HTTPS (Caddy, Cloudflare Tunnel, or nginx) — [setup recipes](docs/remote-access.md#console-authentication-and-remote-access). Agents run with their permission prompts bypassed by default, because a headless agent cannot answer one; use `permission_mode` (`plan`, `accept-edits`, `default`) per flow or per task when you want a narrower sandbox. Run flows and skills whose commands you are willing to grant that.

## Documentation

| | |
|---|---|
| **Start** | [Getting started](docs/getting-started.md) · [The console](docs/console.md) · [Flow files](docs/flows.md) |
| **Run work** | [Workspaces & patches](docs/workspaces.md) · [Supervision](docs/supervision.md) · [Harnesses & Fleet](docs/harnesses.md) · [Skills](docs/skills.md) |
| **Teams & evaluation** | [Crew](docs/crew.md) · [Compare & Derby](docs/compare-and-derby.md) · [Dynamic orchestration](docs/orchestration.md) |
| **Operate** | [Runtime CLI](docs/cli.md) · [Runs on disk & `zori gc`](docs/runs.md) · [Security & remote access](docs/remote-access.md) |
| **Develop** | [Contributing](CONTRIBUTING.md) · [Architecture](docs/architecture.md) · [Releasing](docs/releases.md) |

[examples/](examples/) has ready-to-run flows, including an offline fan-out. The full index is [docs/README.md](docs/README.md).

<p align="center">
  <img src="docs/img/sled.jpg" alt="A team of robot sled dogs pulling one sled under the aurora" width="100%"><br>
  <sub><i>inu-zori</i> — a dog sled: many runners, one load.</sub>
</p>

## Contributing

Issues and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) covers the dev setup, the CI gates and the conventions. Report security issues privately as described in [SECURITY.md](SECURITY.md).

## License

[MIT](LICENSE). zori's DAG planner is adapted from zymi-core.
