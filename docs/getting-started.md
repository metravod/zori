# Getting started

This page takes you from install to a first real multi-agent run in a few
minutes. Every agent runs locally under your own CLI accounts and models; zori
only drives them.

## 1. Install zori

```sh
brew install metravod/tap/zori          # macOS and Linux
```

Or download a prebuilt archive for macOS or Linux (arm64 or x86_64) from
[GitHub Releases](https://github.com/metravod/zori/releases), verify it against
`SHA256SUMS`, and put `zori` on your `PATH`. Later upgrades are `zori update`,
or one click on the version chip in the console. Homebrew installs upgrade with
`brew upgrade metravod/tap/zori`.

To build from source instead, see [CONTRIBUTING](../CONTRIBUTING.md#build-and-run).

## 2. Install the agents you want to drive

Install and sign in to any of the supported CLIs — Codex, Claude Code, OpenCode,
Coddy, pi, Qwen Code, Antigravity (`agy`), Devin — or register your own in
`~/.zori/harnesses.yml` ([how](harnesses.md#adding-a-harness-the-personal-store)).
Then check what zori can see:

```sh
zori harnesses        # which harnesses are installed and take a per-run model
zori models codex     # which models a harness reports on this machine
```

## 3. Try the mechanics offline

The echo flow fans one draft out to three tasks and joins them, using the
built-in `echo` harness, so it spends no tokens:

```sh
zori run examples/smoke-echo.yml --dry-run   # print the plan and the commands
zori run examples/smoke-echo.yml             # run it
```

The run's prompts, outputs and metadata land in `zori-runs/<flow>-<millis>/`
([what's in there](runs.md)).

## 4. Open the console

```sh
cd ~/code/my-project
zori ui
```

Open `http://127.0.0.1:8787`. The console binds to loopback only. On first boot,
pick a **project folder**: it becomes the default working directory for new
nodes and Planner chats. Click it in the top bar to change it later.

Open **Fleet** and use **Edit fleet** to save the harness·model pairs you
actually want to use. The Planner proposes graphs from this roster, and you
drag models onto the canvas from it.

## 5. Build and run a first pipeline

1. Click **New Pipeline**.
2. Drag two different models from **Fleet** onto the canvas. In each card's
   **Brief**, write the same review request, for example *"Review the
   uncommitted diff for correctness bugs; list each with file:line"*. Set their
   **permission mode** to `plan` so they only read.
3. Drag a third model to the right. Pull each reviewer's **●** onto it, and
   give it the brief *"Merge both reviews into one deduplicated list."* An edge
   carries data, so the join's prompt receives both reviews automatically.
4. Click **Run flow**. Cards show status, elapsed time, turns and the agent's
   current activity. Click a card to read its transcript or send a follow-up
   in the same session.

You can let the Planner draft the graph instead: open **Planner**, describe
the job, and choose **Place on canvas** or **Run as new run** when its proposal
looks right ([Planner](console.md#planner)).

In a Git repository each task gets its own worktree, and code changes flow to
downstream tasks as patches. Accepted results are kept as `result.patch` and a
`zori/<run-id>/<task>` branch ([Workspaces](workspaces.md)).

## 6. Or start a Crew

When the work is a conversation rather than a fixed graph, click **New Crew**
and add members with roles (`architect`, `backend`, `qa`, …), each on its own
harness and model. Write to them in **Team Chat** with `@name`. Members consult
and hand off to each other through `zori crew` commands, within a hops budget.
In a Git project each member works in its own worktree, and the team's
integrated work lands on your branch only when you choose **Land**. See
[Crew](crew.md).

## Where next

* [Flow files](flows.md) — write and replay flows as YAML.
* [Supervision](supervision.md) — timeouts, nudges, retries and agent questions.
* [Compare and Derby](compare-and-derby.md) — compare reports and blind-judge implementations.
* [Security and remote access](remote-access.md) — read this before exposing the console or running untrusted flows.
* [Documentation index](README.md)
