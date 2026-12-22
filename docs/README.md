# zori documentation

New to zori? Start with **[Getting started](getting-started.md)**.

## Using zori

| page | read it when you want to… |
|---|---|
| [Getting started](getting-started.md) | install, connect your agents, run a first pipeline or Crew |
| [The console](console.md) | use `zori ui`: canvas, live editing, steering, Planner, self-update, phone |
| [Flow files](flows.md) | write or read a flow YAML: every field, prompt references, failure semantics |
| [Workspaces, worktrees and patches](workspaces.md) | understand where tasks run, how changes are captured and passed downstream |
| [Supervision](supervision.md) | tune timeouts, nudges and retries; answer agent questions (`ASK:`) |
| [Harnesses, models and the Fleet](harnesses.md) | pick models per CLI, set permission modes, add your own CLI, curate the Fleet, save Huskies |
| [Skills](skills.md) | hand nodes standing instructions from a shared store |
| [Compare and Derby](compare-and-derby.md) | compare several reports, blind-judge competing implementations |
| [Crew](crew.md) | run a standing team with a Team Chat, worktrees, integration and landing |
| [Dynamic orchestration](orchestration.md) | let agents spawn reviewers, fix loops and subgraphs within budgets |
| [Runtime CLI](cli.md) | inspect and control runs from a terminal or from inside an agent |
| [Runs on disk](runs.md) | find prompts, outputs and patches; reclaim space with `zori gc` |
| [Security and remote access](remote-access.md) | expose the console safely: auth, HTTPS, reverse proxies |

## Working on zori

| page | contents |
|---|---|
| [CONTRIBUTING](../CONTRIBUTING.md) | dev setup, build, tests and CI gates, conventions, pull requests |
| [Architecture](architecture.md) | source map, the execution engine, the run-state journal, extension points |
| [Releasing](releases.md) | how maintainers cut a release and update the Homebrew tap |
| [Design records](design/) | ADRs for larger features |
| [Release notes](release-notes/) | hand-written notes for recent releases |
| [Security policy](../SECURITY.md) | how to report a vulnerability, and what is in scope |
