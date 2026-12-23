# Harnesses, models and the Fleet

A *harness* is a CLI coding agent zori knows how to drive. This page covers per-harness model selection and permissions, adding your own CLI, the planner catalog, your model Fleet and Huskies (task presets).

## Built-in harnesses

Built-in agent harnesses: `coddy`, `codex`, `opencode`, `claude`, `pi`, `qwen`, `agy` (Antigravity) and `devin`. Two plumbing harnesses need no agent: `echo` (returns its prompt; good for offline smoke tests) and `prompt`. `zori harnesses` shows which ones are installed on this machine.

## Model selection differs per CLI — read this

| harness | per-run model | how |
|---|---|---|
| coddy | ✅ | `coddy -p <prompt> --model <id> --cwd <dir>` (models in `~/.coddy/config.yaml`) |
| codex | ✅ | `codex exec -m <id> -C <dir>` (default in `~/.codex/config.toml`) |
| opencode | ✅ | `opencode acp` — ids are `provider/model[#variant]` (`opencode models` lists yours); zori selects the model (and any `#variant` effort) through ACP session config, and unknown ids fail before the prompt |
| claude | ✅ | `claude -p --model <alias-or-id>` reads the prompt from stdin. `zori models claude` lists models reported by Claude Code. |
| pi | ✅ | `pi -p --provider <p> --model <m>`, prompt on stdin — `model: <p>/<m>` splits at the first `/` (`pi --list-models` lists yours); a bare id or `id:<thinking>` goes to `--model` alone |
| qwen | ✅ | `printf '%s' "<prompt>" \| qwen --model <id> --output-format stream-json` · resume with `--resume <id>` in the same project |
| agy | ✅ | `printf '%s' "<prompt>" \| agy --model <id> --input-format text --output-format stream-json` · resume with `--resume <conversation_id>` (`agy models` lists yours) |
| devin | ✅ | `devin acp --model <id> --process-model in-process` — Agent Client Protocol over stdio, native `session/load` resume |

Coddy runs with `--permission-mode bypass` on first runs and follow-up turns. A task can choose a narrower mode for both, for example `args: ["--permission-mode", "accept_edits"]`.

Codex has no ACP transport, so zori drives `codex exec` JSONL. Because
non-interactive exec cannot answer a human approval prompt, zori pins
`approval_policy="never"`; tool execution is then governed by the selected
sandbox instead of being auto-rejected. Without ACP zori cannot broker an
approval interactively, so in non-bypass modes actions outside the sandbox fail
rather than ask. Codex runs with `-s danger-full-access`.
Its `workspace-write` sandbox keeps `.git` read-only and the network off, so a
headless agent can neither fetch nor commit. A task narrows it with its own
`args`, e.g. a reviewer with `args: ["-s", "read-only"]`; the task's `-s`
replaces the built-in one. Follow-ups use `codex exec resume`, which rejects
`-s`, so zori carries the same sandbox as `--config sandbox_mode="..."` and
re-pins `approval_policy="never"` on every resume. This also repairs Codex
threads created before the headless approval policy was pinned.

OpenCode uses the ACP transport (`opencode acp`). Prompts, streaming, and
`session/load` resume travel over JSON-RPC rather than positional argv. Its
`build`/`plan` session modes are selected through ACP config; `permission_mode:
plan` is read-only, while Bypass/Default are zori's client-side answers to
`session/request_permission` (Bypass auto-approves, Default asks an interactive
operator or rejects unattended). OpenCode has no accept-edits mode, so
`permission_mode: accept-edits` is rejected explicitly. Legacy flow args
`--auto` and `--auto=false` are still understood as Bypass/Default for
migration, but are not passed to `opencode acp`; removed one-shot flags such
as `--format`, `--model`, and `-s` fail with a migration error.

Claude Code runs with `--permission-mode bypassPermissions` on first runs and
follow-ups. Choose a different mode with task `args`, for example
`["--permission-mode", "acceptEdits"]`. Steering uses `--resume <session_id>`
and requires Claude Code's saved conversation.

pi has no tool-permission prompts, so zori sets no bypass flag. In print and JSON mode pi skips untrusted project-local resources (`.pi/` extensions, settings); a task that needs them passes `args: ["-a"]`. Tracked runs create a session with `--mode json --session-dir <run>/sessions --session-id <id>`. Follow-ups open it with `--session <id>` and replay the task's process flags. A missing session fails before the follow-up reaches the model. pi normally restores the saved model. If the task supplies `--api-key` or `--provider`, zori repeats its configured model because pi requires it on the command line. zori checks the session ID, the final assistant message and the `agent_settled` event before passing the answer downstream. pi can exit 0 on a model error in JSON mode. See the [pi 1.7.0 CLI reference](https://github.com/earendil-works/pi/blob/v1.7.0/packages/coding-agent/docs/cli.md) and [JSON event reference](https://github.com/earendil-works/pi/blob/v1.7.0/packages/coding-agent/docs/json.md).

Qwen Code runs with `--approval-mode=yolo` on first runs and follow-up turns.
Choose a narrower mode with `args: ["--approval-mode", "plan"]`. Steering
uses `--resume <session_id>` in the same project and requires chat recording.
Zori repeats the task's model choice on follow-ups so Qwen keeps the same model.

Antigravity (`agy`) reads the prompt from stdin (`--input-format text`) and runs
with `--dangerously-skip-permissions` on first runs and follow-up turns. Choose
a narrower mode with `args: ["--mode", "plan"]` or `["--mode", "accept-edits"]`
(the task's `--mode` replaces the built-in bypass flag). Steering resumes the
saved conversation with `--resume <conversation_id>`, repeating the task's
`--model` so Antigravity keeps the same model across turns.

Devin runs over ACP (`devin acp`), like OpenCode: prompts, streaming, thoughts,
tool calls, permission requests and token usage travel over JSON-RPC, and
follow-ups resume the session with `session/load`. All four semantic permission
modes are answered on the ACP side. A pre-ACP personal `devin` entry in
`~/.zori/harnesses.yml` (print mode with `-p`/`--prompt-file`) is migrated onto
the ACP connector automatically, keeping a custom binary path and env.

## Permission modes

Every built-in agent with permission flags (`coddy`, `codex`, `opencode`, `claude`,
`qwen`, `agy`, `devin`) also honours a semantic
`permission_mode` field on a task (or as a flow default): `bypass` (default),
`accept-edits`, `plan`, or `default`. Each harness maps the chosen mode to its
own CLI flag on first runs and follow-ups; explicit task `args` still take
precedence. Not every CLI has every semantic mode: the console only offers the
modes the harness supports, and a YAML-only unsupported non-bypass mode degrades
to that harness's non-bypass default rather than silently keeping bypass. An
explicit `bypass` likewise restores the harness's bypass flags when an override
narrowed its default args. In the console, switch any node's mode from its
**Brief** tab and rerun it with the change — nodes with bypass disabled show a
subtle mode tag on their card.

Custom harnesses in `~/.zori/harnesses.yml` can opt in with a
`permission_modes:` map from the semantic names to that CLI's arguments:

```yaml
my-agent:
  command: ["my-agent", "run"]
  permission_modes:
    bypass: ["--approve-all"]
    accept-edits: ["--approve", "edits"]
    plan: ["--approve", "none"]
    default: []
```

Use `ZORI_CODDY_BIN`, `ZORI_CODEX_BIN`, `ZORI_OPENCODE_BIN`, `ZORI_CLAUDE_BIN`,
`ZORI_PI_BIN`, `ZORI_QWEN_BIN`, `ZORI_AGY_BIN` or `ZORI_DEVIN_BIN` to select another executable.

`zori models` and the console's Fleet panel discover models from the Coddy
configuration, `codex debug models`, `opencode models`, the Claude Code SDK
initialization response, `pi --list-models` (as `provider/model`), Qwen
Code's user `settings.json` (`modelProviders` and `model.name`), and `agy models`. Qwen's interactive
`/model` picker can also include provider presets and project settings. A custom
harness becomes listable by giving its override a `models_cmd`: an argv whose
stdout is one model id per line.

## Adding a harness: the personal store

Besides the built-ins and a flow's own `harnesses:` block there is a personal
layer: **`~/.zori/harnesses.yml`** — machine-personal state next to the skills
store and the fleet (D11). Precedence is tightest last: built-in → personal →
the flow's block, so a personal entry on a built-in id refines it everywhere
(a flow can still narrow it per flow), and a new id becomes a first-class
harness at once — it appears in `zori harnesses`, `zori models`, `zori
catalog`, `/api/harnesses`, the console's Fleet panel
and the planner brief without touching any flow. The plumbing ids `prompt`
and `echo` cannot be redefined here; a malformed file is ignored with a
warning, never fatal.

The schema is the same map of overrides a flow accepts:

```yaml
# ~/.zori/harnesses.yml

# A new, text-only CLI agent.
my-agent:
  description: "Our in-house agent — good at SQL migrations."
  command: ["my-agent", "run"]
  model_flag: "--model"
  prompt_via: arg                  # arg | stdin | file
  prompt_arg: "-p"                 # the flag before the prompt (-p "<prompt>")
  prompt_file_flag: "--prompt-file"
  prompt_file_args: ["-p"]         # keep print mode when the prompt goes via file
  transcript_chat: true            # follow-ups replay the saved conversation
  extra_args: ["--yes"]
  replaceable_flags: ["--yes"]     # a task's args may swap this flag
  models_cmd: ["my-agent", "models"]   # one model id per line
  model_notes:
    fast-1: "Cheap; fine for reviews."

# Refining a built-in: list Devin's models in the Fleet.
devin:
  models_cmd: ["sh", "-c", "devin models list --format json | jq -r '.families[].variants[].model_uid'"]
```

`command` is the only required field for a new id. With `transcript_chat: true`, the console shows the agent's
`ASK:` or `ASK_INLINE:` message in a question card. Answer there to continue.
A follow-up starts the same CLI in the node directory with the saved prompt,
previous replies and your message. That prompt goes through `prompt_file_flag`
when the harness has one, preceded by `prompt_file_args`; a CLI whose print
mode rides on `prompt_arg` (like `-p` above) must list it there, or the follow-up
opens an interactive session that never replies. Each turn uses the task's configured model
and tool permissions. A finished node also accepts messages through **Send & steer**.
Older completed runs can recover the conversation from a matching saved attempt.
`zori harnesses` lists every resolvable harness with its source
(`builtin` / `personal`), whether per-run models work and whether the binary
was found on PATH.

## Planner catalog

`zori catalog` prints a JSON snapshot of the harnesses resolvable on this
machine — built-ins plus the personal store (`~/.zori/harnesses.yml`). The
console exposes the same inventory at `GET /api/catalog`. `zori catalog --flow
path/to/flow.yml` also resolves that flow's custom harnesses (its block wins
per id), listing commands and operator notes.

Each entry describes the harness, per-task model selection, session resume,
executable presence, discovery status and the default model when known.
`models` contains exact IDs advertised by the harness. Codex supplies catalog
descriptions, context windows, input modalities and reasoning levels. Coddy
reads limits from its configured model entries. OpenCode uses its CLI for IDs
and enriches exact matches from its local registry cache, including context
and output limits, tool calling and modalities. pi reports the models it has
credentials for with reasoning and image support; its default is
`defaultProvider`/`defaultModel` from `~/.pi/agent/settings.json` (or
`$PI_CODING_AGENT_DIR`). A model listing alone does
not verify that the account can execute an individual model.

Codex account quota comes from `account/rateLimits/read` in the installed
Codex app server. `quota` contains the reported usage windows, percent used and
Unix reset times, with separate buckets when reported. `ordinary_usage_allowed`
is the provider's own signal. Unknown fields and `quota: null` mean no data.
The snapshot carries `observed_at` in Unix seconds. Account quotas can be
shared across models; consult the bucket association before routing a task.

Add short, task-specific guidance in a flow using the exact model ID:

```yaml
harnesses:
  opencode:
    description: "Runs coding tasks through our configured providers."
    model_notes:
      "my-provider/my-model": "Passed our short SQL-review cases."
```

Notes appear as `operator_note` alongside source metadata for discovered
models. Unknown IDs in notes do not create candidates. An unavailable model
list or quota source leaves the other harness entries usable.

## The model fleet

The console's **Fleet** panel lists your roster first ("Your fleet"), then
groups models by harness using the live catalogs. Choose **Edit fleet**,
expand a harness, select the models to include, and click **Save fleet**.
**Configure fleet** in the Planner opens the same editor. To start a new
planner chat in the console, save at least one model from an agent that
supports continuing a session.
The roster lives in `~/.zori/fleet.json` (`GET/PUT /api/fleet`) —
machine-personal state next to the global skills store (D11), never in a
project checkout.

What the fleet *does*: planner chats receive it as a **Model fleet** section
of their brief, so a proposed graph draws `model:` values from the
operator's own roster instead of the whole catalog. It does not hard-constrain
anything — the task editor's Model field still accepts any id, and a saved
pick whose harness has vanished stays visible in the picker (marked, removable)
rather than being silently dropped. The server validates on save: an entry
must name an installed agent harness that honours per-run models, so the
runner never meets a fleet pair it would refuse at boot.

## Huskies

A husky is a named task preset in the **Huskies** tab of **Fleet**. Use
**Edit fleet** and **New husky** to configure a harness, model, working
directory, skills and the fields it should supply. Click a husky to add it
to the canvas, or drag it into position. The node's **Brief** shows its
preset name. **Detach** clears the reference and keeps the resolved fields.

Personal presets are stored in the `huskies` array of `~/.zori/fleet.json`
alongside `models`. A personal preset with the same name as a built-in
replaces the whole preset. **Customize** copies a built-in for editing,
and **Reset to built-in** removes the personal copy.

In YAML, add `husky: reviewer` to a task. Zori fills any unset fields when
the flow loads. The task's harness takes precedence, so a preset model is
only inherited with a matching or unset task harness. Preset skills come
first and duplicates are removed. Task environment values override preset
values per key. A nonempty task `args` list replaces the preset list.
The preset's working directory can be absolute or start with `~/`.

The built-in `compare` and `derby` huskies are described in
[Compare and Derby](compare-and-derby.md).

The built-in **`planner`** husky is a runtime subplanner for [batch
spawn](orchestration.md#batch-spawn-delegate-a-subgraph): it decomposes its delegated scope
into a small subgraph and commits it with `zori spawn --file`. Like `compare`
and `derby` it is **harness-less** — it ships no `harness`/`model` — so,
exactly as for those two, you supply or select a harness and model from your
saved Fleet wherever you use it. Its playbook is the built-in `zori-subplanner`
skill. `compare`, `derby` and `planner` are the built-ins compiled into the
binary; a `reviewer` husky is a preset you save yourself in the Huskies tab
(the examples use one).
