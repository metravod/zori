# Zori

Hand one task to several CLI coding agents at once, watch them work side by side, and pass their answers to whoever reconciles them. You draw the graph in the browser — or describe the job and let the planner draw it.

<!-- ![The Zori console: a fan-out graph mid-run](docs/img/console.png) -->

## Start

```sh
brew install metravod/tap/zori
zori ui
```

That is the whole setup. `zori ui` serves a local console at `http://127.0.0.1:8787`; pick a project folder on first boot and you are on the canvas. Prebuilt macOS and Linux binaries for arm64 and x86_64 are on [GitHub Releases](https://github.com/metravod/zori/releases) — verify the archive against `SHA256SUMS`, drop `zori` on your PATH, and from then on `zori update` upgrades it in place (Homebrew installs use `brew upgrade`).

You also need the agents themselves: install and sign in to the CLIs you want. Zori drives **Codex**, **Coddy**, **OpenCode**, **Claude Code**, **pi** and **Qwen Code**, each with your own account and models. `zori harnesses` shows which ones it can find.

## Build the graph

Drag a harness·model chip from **Fleet** onto the canvas, write the task's brief, pull a card's **●** onto another card to wire them. An edge carries data: the downstream prompt receives each input's result under `# <id>`. Then **▶ Run**.

Or skip all of that: open **Planner**, describe the job, and the supermodel proposes a graph. Zori validates the proposal before you see it and nothing launches until you say so — **Place on canvas** to edit it first, or run it as is.

<!-- ![The planner proposing a review graph](docs/img/planner.png) -->

No YAML to write, no config file to learn — the fleet, the briefs, the wiring and the working directories all live in the console. (Zori does save each graph as a flow file, so you can commit one and replay it headlessly with `zori run <flow>.yml`. Writing one by hand is an option, not a step.)

## While it runs

- Each card shows its status, elapsed time, turns, output size and the agent's current line — including print-mode agents that keep their pipes quiet until the end.
- A watchdog extends a deadline when there is real progress, retries what fails, nudges a stalled reply, and brings an agent's question to your **Inbox** instead of letting the run hang.
- Open a node to read the transcript or send a follow-up: it resumes that agent's own session. A changed answer marks everything downstream stale, and **Rerun stale** refreshes it.
- A live run stays editable: add a node and it starts once its inputs are done; wire, unwire or delete anything that is not currently working.

Every run keeps its prompts, outputs and attempt metadata under `zori-runs/`.

## Planned

- **A real Compare.** Siblings already open side by side with their time, turns and attempts, but reading two long answers against each other still means scrolling both. Aligning and diffing them properly is the next step.
- **A kennel of huskies.** A husky is a whole working setup in one chip — harness, model, working directory and skills — that you drop on the canvas ready to pull. Fleet today pairs only a harness with a model.
- **A console that fits a phone.** Check on a run, read an answer, unblock a question from wherever you are.

## Before you point it at real work

The console binds to loopback and has **no authentication** — keep it there unless you front it yourself. Agents run with their permission prompts bypassed by default, because a headless agent cannot answer one; a task can choose a narrower mode. Run flows and skills whose commands you are willing to grant that.

The [usage guide](docs/guide.md) covers the console in full, the watchdog, model discovery per CLI, skills and the personal stores. [examples/](examples/) has an offline fan-out you can run without any account.

## License

[MIT](LICENSE). Zori's DAG planner is adapted from zymi-core.
