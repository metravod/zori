# Workspaces, worktrees and patches

Where a task runs decides what it can touch and how its changes travel. In a Git repository zori gives every Pipeline task its own worktree by default, captures what the agent changed, and hands those changes downstream as patches. (Crew teams have their own worktree model — see [Crew › Worktree isolation](crew.md#worktree-isolation-integration-and-landing).)

## Workspace modes

| `workspace` | Where the task runs |
|---|---|
| Omitted (automatic) | In a Git checkout, each task gets its own worktree. Outside Git, each task gets its own scratch directory. If worktree setup fails, Zori uses scratch and records the cause in stderr and `metrics.workspace_fallback`. |
| `worktree` | Requires Git and fails the task if checkout setup fails. |
| `task` | Uses `tasks/<task>/work`, with the existing explicit `cwd` override. |
| `flow` | Runs in place in the task's explicit `cwd`, the flow's `cwd`, or Zori's own directory. |

For a worktree, Zori finds the repository from the task's `cwd`, the flow's
`cwd`, or Zori's own directory, in that order. An in-repo subdirectory maps
to the corresponding directory in the worktree. `${task.work}` and
`ZORI_TASK_WORK` point at the worktree root. Existing flows with
`workspace: task` or `workspace: flow` keep their cwd rules.

## Pinned base and patch chaining

**Commit what the agents should start from.** Zori pins each
repository's HEAD in `manifest.json` at admission. The worktrees start at that
commit even if HEAD moves during the run. Local uncommitted files stay in the
original checkout. For a regular task, Zori applies completed upstream patches
in transitive topological post-order, using each ancestor's incremental
`delta.patch` exactly once so diamond-shaped DAGs do not collide on inherited
edits. Runs created before `delta.patch` fall back to cumulative `result.patch`;
such a legacy patch is skipped only when the whole patch is already present,
so partially overlapping legacy diamonds can still conflict. A required
dependency's conflict fails the node with `patch-conflict`. An optional
dependency's conflict is reported in the brief and the rest of its inputs still
apply. Derby and Compare read the separate results of their dependencies. A
fresh retry recreates the task's starting tree and reapplies its inputs. If an
interrupted attempt left uncaptured edits, Zori saves them under the new
attempt's `before-reset/` directory before resetting. Steer resumes in the same
worktree.

## What a worktree attempt records

Each worktree attempt records a binary-capable `changes.patch` relative to
the pinned base, an incremental `delta.patch` relative to the post-dependency
tree, and `diffstat.json` with counts and post-image hunk ranges. Capture
includes tracked/index changes and — subject to the generated-artifact
boundary below — working-tree untracked files that Git does not ignore. The
accepted cumulative result is saved as `result.patch` and
`result.json`. Zori records it on the `zori/<run-id>/<task>` branch, whose
name is saved in the task's artifact directory. Apply `result.patch` from the
original repository with `git apply /path/to/result.patch`, merge the result
branch, or restore selected paths from it with
`git checkout <branch> -- <path>`.

## The capture boundary

Capture has an explicit generated-artifact boundary. Before zori performs its
own implicit intent-to-add for capture, it skips working-tree-only files below
these directory components at any depth: `target`, `node_modules`, `.venv`,
`venv`, `__pycache__`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache`, `.tox`,
`.next`, `.nuxt`, `.turbo`, `.parcel-cache`, `.gradle`, `DerivedData`, `Pods`,
`coverage` and `zori-owned`. The rules match exact components only: a file or
directory such as `src/targets` is unaffected, and a plain file named
`target` is not excluded merely because of its name. Ambiguous names such as
`build`, `dist` and `out` are
**not** excluded merely by name because they often contain meaningful source.
When generated files are skipped, `diffstat.json` carries
`capture_exclusions` with a count of collapsed skipped paths (a wholly
untracked generated directory counts once rather than once per file inside),
up to 32 example paths and the rules that matched. They are therefore visible
rather than silently dropped, without making capture memory proportional to a
large generated tree.

The filter never rewrites tracked content or the user's index. Changes to a
file already tracked by Git are captured even inside one of those directories,
because tracking it is stronger evidence of intent than the directory name.
Likewise an agent/operator can deliberately capture an otherwise untracked or
ignored file by staging it (`git add`, or `git add -f` where an ignore rule
applies) before the process exits. Without that explicit intent, Git-ignored
untracked files remain outside patches: ignore rules often protect secrets and
machine-local state, so zori does not bulk-force them into transferable patch
artifacts. Meaningful unignored source files outside the narrow generated
rules, including binary files, remain part of `changes.patch`/`delta.patch` as
before.

## Retention

Worktrees, branches and attempts are retained until the operator explicitly
reclaims them with [`zori gc`](runs.md#retention-and-garbage-collection). The command
unregisters validated zori worktrees, deletes exact `zori/<run-id>/<task>`
branches and removes terminal run directories as one audited operation. An
external runs root keeps run artifacts outside the project checkout.

## Zori-owned execution environment

Harness processes inherit zori's normal process environment, minus zori's
control/auth credentials and plus connector/task `env` pairs. Zori also
installs controlled defaults before those configured pairs (so an explicit
connector/task value still wins per key):

| variable | default | lifetime / tradeoff |
|---|---|---|
| `ZORI_OWNED_DIR` | `<run>/zori-owned` | root of disposable zori-owned execution state |
| `TMPDIR`, `ZORI_TMPDIR` | `<run>/zori-owned/tmp/<task>/<attempt>` | fresh for every execution attempt (`r0`, `r1`, steer nonce); prevents a failed attempt's mutable temp files from contaminating the retry |
| `TEMP`, `TMP` (Windows only) | same attempt-local directory | Windows toolchains generally do not honor POSIX `TMPDIR`; both conventional variables stay inside the same zori-owned boundary |
| `ZORI_BUILD_DIR` | `<run>/zori-owned/build/<task>` | shared by the task's retries/steers for incremental build reuse |
| `CARGO_TARGET_DIR` | `<run>/zori-owned/build/<task>/cargo-target` | shared by the task's attempts, avoiding a cold Rust build on every retry without sharing target state between independent tasks |

`CARGO_HOME` is deliberately not redirected: registry/dependency caches keep
their normal user-level reuse, while compile output no longer lands in the
checkout's `target/` or in ambient `/tmp`. This is the explicit isolation
tradeoff: temp state is attempt-local, Rust compile artifacts are task-local
and reusable, and independent tasks do not contend over one target dir. A
flow that deliberately wants another location can set `TMPDIR` or
`CARGO_TARGET_DIR` in connector/task `env`; the value is then outside the
zori-owned retention boundary by the operator's choice. Only variable names
are recorded in `meta.json`, never values.

`zori-owned/inventory/<task>/<attempt>.json` is the schema-1 inventory record
for these allocations. Its `paths` object is relative to the run directory
and authoritative; `absolute_paths_at_creation` is diagnostic only because a
run tree can move. `env_defaults` names the variables for which zori-owned
defaults were allocated; a deliberate connector/task override does not rewrite
the inventory or bring the external location into that boundary. Machine-readable
`ownership`, `disposable`, `user_source_allowed` and `retention` fields
distinguish attempt temp state (`scope: "attempt"`, never reused) from
reused task build caches (`scope: "task"`), with lifecycle hints such as
`attempt-terminal` and `task-inactive`. `zori gc` uses those records as the
only authorization for cache cleanup; it does not infer cache ownership by
scanning arbitrary user worktrees. This layout is an
ownership and inventory contract, **not an OS sandbox**: zori refuses
pre-existing symlinked components when allocating these directories, but agent
processes still run with their normal filesystem permissions.

One deliberate compatibility limit remains: because the controlled temp root
lives below the run directory, a long runs-root/run-id/task path can exceed
the small `AF_UNIX` `sun_path` limit (108 bytes on Linux, 104 on macOS) when a
tool creates a Unix socket directly inside `$TMPDIR`, even though ordinary
file creation still works. Zori does not silently fall back to ambient `/tmp`:
for a tool that needs Unix sockets in its temp directory, set a deliberately
short `TMPDIR` in connector/task `env` and treat that location as
operator-managed outside zori's retention boundary. On Windows, zori sets
`TEMP` and `TMP` as well as `TMPDIR` because many native tools ignore the
POSIX variable.
