# Skills

A *skill* is a markdown file of standing instructions you hand to a node so it
knows something the prompt alone doesn't — a house style, an API cheat-sheet,
how to emit valid zori YAML. At run time each named skill is read, its YAML
frontmatter stripped, and injected into that node's starting prompt as a
`# Skill: <name>` section — placed after the dependency-fed `# <id>` sections
and before the `# Output` spec, so the skill reads as context and the thing you
actually want back still lands last.

Attach skills by name in the YAML — on the flow (every task gets them) and/or
on a task (appended to the flow's, de-duplicated):

```yaml
name: config-bot
skills: [zori-config]            # every task carries this cheat-sheet
skills_dirs: [./team-skills]     # extra search paths, earlier wins (tilde ok)
tasks:
  - id: draft
    harness: coddy
    model: neuraldeep/kimi-k2.6
    in: "Build a review flow of three independent agents and a build"
    skills: [russian-style]      # this node also carries team-skills/russian-style.md
```

A name resolves across a four-layer store, highest priority first: the flow's
`skills_dirs` → the per-project `zori-skills/` → the global `~/.zori/skills` →
the **built-ins** compiled into the binary. So you can shadow a built-in by
dropping your own `zori-skills/zori-config.md` — same name wins. An unresolvable
name is a **plan-time error** (like an unknown `${…}` reference), never a silent
skip, so a typo fails the boot rather than quietly sending a node off without
its context.

`zori skills` lists everything reachable right now — the built-ins plus every
`<name>.md` in the stores (pass `--flow path.yml` to include that flow's
`skills_dirs` too). The console exposes the same inventory at `GET /api/skills`.

**The built-in `zori-config` skill** is a cheat-sheet of the whole flow schema —
every `Flow`/`Task` field, the `${steps…}`/`${inputs…}` references, the harness
capability table, a worked example — written so a model can turn a plain-language
brief into *valid* zori YAML. Alongside it, **the built-in `zori-planner` skill**
carries the *discipline* rather than the syntax: which phases to walk (discuss →
agree → emit the graph), when to fan out versus keep a node single, how to pick a
harness, and the two hard boundaries the planner chat leans on — *never save a
file, never launch a pipeline* (see below). The console's planner chat
(**Chat with the model**) attaches **both** automatically: start the chat and the model
already speaks flow *and* keeps to the protocol, so "make me a three-reviewer flow"
comes back as a config the builder can render. Send an explicit `skills` list —
including an empty one — to override that default; the chat's skills toggle in the
dialog controls it, and it round-trips into the node so reopening the chat keeps them.

Two more built-ins drive dynamic orchestration rather than flow authoring.
**`zori-team`** injects the live "# Zori team context" (your identity, the
colleagues list, available `zori` actions) into spawned nodes; it is listed
automatically for orchestration nodes and carries the batch and independence
semantics of [batch spawn](orchestration.md#batch-spawn-delegate-a-subgraph). **`zori-subplanner`**
is the runtime delegation playbook for the `planner` husky: it teaches a running
node to inspect `zori context` / `zori team` / `zori fleet`, decompose *only its
delegated scope* into a small (normally 1–4 node) graph, prefer independent
dependencies, write `$ZORI_TASK_WORK/subgraph.yml`, and commit it with
`zori spawn --file` — and never to emit a ` ```zori-flow ` block. It is
deliberately **not** the same as `zori-planner`: that skill is the *conversational*
Planner-chat protocol for proposing a flow's initial graph, whereas
`zori-subplanner` is an in-run agent expanding a live graph through the CLI.

The built-in skills ship in the repo's top-level **`skills/`** directory
and are baked into the binary
with `include_str!` (`src/skills.rs`), not read from disk at run time — which is why
a fresh clone needs no install step to speak flow. To add one, drop a markdown file
in `skills/` and wire it into `src/skills.rs`: an `include_str!` const, a resolver
arm, and its name in the `BUILTINS` list.
