<h1 align="center">zori▌</h1>

<p align="center">
  <b>One task, a whole team of CLI coding agents.</b><br>
  Hand it to several agents at once, watch them work side by side,<br>
  and pass their answers to whoever reconciles them.
</p>

<p align="center">
  <a href="https://github.com/metravod/zori/releases/latest"><img alt="release" src="https://img.shields.io/github/v/release/metravod/zori?color=3b82f6&label=release"></a>
  <a href="https://github.com/metravod/zori/actions/workflows/ci.yml"><img alt="build" src="https://img.shields.io/github/actions/workflow/status/metravod/zori/ci.yml?branch=main&label=ci"></a>
  <img alt="platforms" src="https://img.shields.io/badge/macOS%20%7C%20Linux-arm64%20%7C%20x86__64-555">
  <a href="LICENSE"><img alt="license" src="https://img.shields.io/badge/license-MIT-22c55e"></a>
</p>

<p align="center">
  <a href="#start">Start</a> ·
  <a href="#build-the-graph">Build the graph</a> ·
  <a href="#while-it-runs">While it runs</a> ·
  <a href="#compare-the-answers">Compare</a> ·
  <a href="#from-your-phone">Phone</a> ·
  <a href="docs/guide.md">Guide</a> ·
  <a href="docs/releases.md">Releases</a>
</p>

<p align="center">
  <img src="docs/img/console.png" alt="The zori console: a six-agent graph mid-run" width="100%">
</p>

You draw the graph in the browser — or describe the job and let the planner draw it.

## Start

```sh
brew install metravod/tap/zori
zori ui
```

That is the whole setup. `zori ui` serves a local console at `http://127.0.0.1:8787`; pick a project folder on first boot and you are on the canvas. Prebuilt macOS and Linux binaries for arm64 and x86_64 are on [GitHub Releases](https://github.com/metravod/zori/releases) — verify the archive against `SHA256SUMS`, drop `zori` on your PATH, and from then on `zori update` upgrades it in place, or the console's version chip does it with one click (Homebrew installs use `brew upgrade`).

You also need the agents themselves: install and sign in to the CLIs you want. zori drives **Codex**, **Coddy**, **OpenCode**, **Claude Code**, **pi**, **Qwen Code** and **Antigravity (`agy`)**, each with your own account and models. `zori harnesses` shows which ones it can find.

## Build the graph

Drag a harness·model chip from **Fleet** onto the canvas, write the task's brief, pull a card's **●** onto another card to wire them. An edge carries data: the downstream prompt receives each input's result under `# <id>`. Then **Run flow**.

Or skip all of that: open **Planner**, describe the job, and the supermodel proposes a graph. zori validates the proposal before you see it and nothing launches until you say so — **Place on canvas** to edit it first, or **Run as new run** to launch it as proposed.

<!-- ![The planner proposing a review graph](docs/img/planner.png) -->

No YAML to write, no config file to learn — the fleet, the briefs, the wiring and the working directories all live in the console. (zori does save each graph as a flow file, so you can commit one and replay it headlessly with `zori run <flow>.yml`. Writing one by hand is an option, not a step.)

## While it runs

- Each card shows its status, elapsed time, turns, output size and the agent's current line — including print-mode agents that keep their pipes quiet until the end.
- A watchdog extends a deadline when there is real progress, retries what fails, nudges a stalled reply, and brings an agent's question to your inbox (**need you** in the top bar) instead of letting the run hang.
- Open a node to read the transcript or send a follow-up: it resumes that agent's own session. A changed answer marks everything downstream stale, and **Rerun stale** refreshes it.
- A live run stays editable: add a node and it starts once its inputs are done; wire, unwire or delete anything that is not currently working.
- **Huskies** are named task presets in the Fleet — harness, model, working directory, skills, args and env in one chip you drop on the canvas.

Every run keeps its prompts, outputs and attempt metadata under `zori-runs/`.

## Compare the answers

Several agents on one task give you several reports that agree on some points and differ on others. Select those nodes, add the built-in **compare** husky and pick a Fleet model for it. It lands to their right, wired to each one. Its agent maps which ideas every agent had, which only some had, and which only one had. **Open analysis** shows those groups, each idea anchored to a verbatim quote highlighted in the source's output. Select any text and **Ask** to question the compare agent in its own session.

For coding tasks, wire the same arms to a **derby** husky and give it a test command. Each arm works from the same commit in its own Git worktree. The judge scores lettered patches and reports against the check results. **Open derby** reveals the agents, their scores, and the evidence behind each score. [Derby guide](docs/guide.md#judge-implementations-with-derby)

## From your phone

Below 768px the console switches to a phone layout. **Inbox** collects the open run's questions, failures, stale nodes and planner proposals as cards you can answer or rerun with one tap. **Runs** shows a run as a vertical graph, one row per level, with **Stop run** at the top. A node opens full screen with its transcript, output, brief and a follow-up box. A compare node's analysis opens full screen too. **Launch**, **Planner** and **Fleet** work there as well. Editing the canvas is still a desktop job.

To reach the console from a phone, bind it to an address the phone can reach, such as your machine's Tailscale IP: `zori ui --bind 100.x.y.z:8787`. The console has no authentication, so use a private network, not a public interface.

## Before you point it at real work

The console binds to loopback and has **no authentication**. Keep it there, on a private network, or behind a proxy you control. Agents run with their permission prompts bypassed by default, because a headless agent cannot answer one; a task can choose a narrower mode. Run flows and skills whose commands you are willing to grant that.

The [usage guide](docs/guide.md) covers the console in full, the watchdog, model discovery per CLI, skills and the personal stores. [examples/](examples/) has an offline fan-out you can run without any account.

<p align="center">
  <img src="docs/img/sled.jpg" alt="A team of robot sled dogs pulling one sled under the aurora" width="100%"><br>
  <sub><i>inu-zori</i> — a dog sled: many runners, one load.</sub>
</p>

## License

[MIT](LICENSE). zori's DAG planner is adapted from zymi-core.
