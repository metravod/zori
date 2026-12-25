# Compare and Derby

Several agents on one task give you several answers. Zori ships two built-in, harness-less huskies to make sense of them: **compare** maps ideas across reports, **derby** blind-judges competing implementations against an objective check. You supply the judge's harness and model from your Fleet.

## Compare reports

The built-in `compare` husky maps ideas shared by all, some or only one
of its input nodes. When you add it from the palette, pick a harness and
model from your saved Fleet. With two or more nodes selected, Compare
is placed to their right and wired to each. In YAML, set a Fleet harness
and model and list the source nodes in `depends_on`.

```yaml
- id: compare
  husky: compare
  harness: codex
  model: gpt-5-codex
  in: ""
  depends_on: [claude-review, pi-review]
```

In the console, a compare node reads the outputs wired into it; **Open analysis** in its chat (or on its card) shows the grouped ideas, each anchored to a verbatim quote highlighted in the source's output, with time/turns/attempts metrics in the header. Select any text and **Ask** to steer the compare agent's own session.

## Judge implementations with Derby

Commit the shared starting point. Wire a brief to each coding arm, add the
**derby** husky from the Fleet, pick its judge model, and wire the arms into
it. In the judge's **Brief**, set **Objective check** to the project's test
command. For example, a YAML judge for three existing nodes looks like this:

```yaml
- id: judge
  husky: derby
  harness: codex
  model: gpt-6.2-sol
  depends_on: [plain, skilled, alternate]
  check: python3 -m unittest -v
  in: |
    Judge how well the implementations solve the brief.
    criterion: Covers empty input and boundary values
```

The server runs the same shell command in each dependency's worktree with a
600-second timeout (override with `ZORI_DERBY_CHECK_SECS`). A failed check
appears on the arm's card. The judge receives lettered reports, patches,
measured metrics and check results. Keep identifying details out of the
arms' own reports when you want a blind comparison.

Set `check_repeats: N` (1–10) on the judge to run the check N times per arm;
the combined result is green only when every repeat is green, and a `flaky`
flag marks mixed outcomes. Give replicate arms the same `condition:` label
(1–200 chars) to declare trials of one experimental condition: the judge
sees the trial grouping and server-computed medians, never the condition
names. Derby nodes judging the same arm set share one blind-letter mapping,
so a panel of judges produces comparable verdicts. The served report also
records each arm's pinned base commit and the zori version that froze the
dossier.

An arm can also be a small pipeline instead of a single node. Label every
stage of a pipeline — including the sink that a Derby `depends_on` points
at — with the same `arm: <label>` on each task. Zori expands each labelled
sink into its transitive same-label ancestors (dependency order, sink
excluded) and shows the judge bounded per-stage evidence: positional aliases
(`A.1`, `A.2`, … — never node ids), status, metrics, diff stat and hunk
locations, a truncated output, and the stage's own `delta.patch` when the
arm's patches fit the dossier budget. The arm-level check still runs only on
the sink's worktree. Pipeline arms use a different default rubric
(`pipeline-solved`, `stage-quality`, `error-recovery`, `resource-use`)
unless the judge's `in:` overrides it. The console shows a stage count and
an expandable stage list on the arm card.

The defaults score task completion, collateral changes, code quality and
report accuracy from 0 to 2. Use a line such as
`replace code-quality: Follows the repository's streaming API` to override a
criterion. An optional suffix such as `; 0=missing; 1=partial; 2=complete`
defines the three labels.

## Judge whole runs with `zori derby`

Derby can also compare **entire runs** — the same flow executed under
different harness/model/skill mixes. This is a command, not a flow node:

```bash
zori derby --runs run-a,run-b,run-c \
  [--harness codex --model gpt-6.2-sol] \
  [--check "python3 -m unittest -v"] [--in "judge brief / rubric overrides"] \
  [--label run-a=fast,run-b=slow] [--name my-experiment]
```

`--harness`/`--model` may be omitted when a `derby` husky preset (fleet or
personal) supplies them; otherwise the judge run fails at plan time with
"needs a harness".

`--runs` takes 2–8 run ids that must exist under the runs root and be
pipeline runs; `--label run_id=condition` (or `run_id=cond` embedded in
`--runs`) groups them into trial groups. The command boots an ordinary
single-node judge run (`view: derby`, flow name `run-derby:<name>`); its
arms are the compared runs. Each arm shows every node of that run as
bounded stage evidence (positional aliases, status, metrics, diff stats,
truncated outputs), the terminal nodes' patches, and run-level aggregates
(secs, tokens, cost, failed/skipped counts). An optional `--check` runs in
a surviving terminal-node worktree of each compared run, or reports
`worktree-gone` after cleanup. Run derbies use their own rubric
(`run-completed`, `artifact-correctness`, `efficiency`, `robustness`)
unless `--in` overrides it, and the verdict lives in the judge run — the
compared runs are never annotated. In the console the arm card shows a
**run** badge that opens the compared run.

Patch sources differ deliberately by audience: the judge's per-node
evidence is each node's `delta.patch` (change against its own base), while
the operator's **Code** view downloads each terminal node's cumulative
`result.patch` — the full diff of that node's worktree against the run's
base commit. On a multi-node run the judge therefore sees per-stage deltas
plus diff stats, and the operator sees the final artifacts.

**Open derby** shows the arm identities and the judge's conclusions. Use
**Code** for patches, **Approaches** and **Scores** to inspect the cited
evidence, and **Timeline** to open an arm's transcript. **Text compare**
opens the same reports in the text analysis window. **Apply** shows each
retained branch and a patch download. The API serves the report at
`GET /api/runs/:id/derby/:node` and the text comparison at `?as=compare`.
