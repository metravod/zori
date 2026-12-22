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

The defaults score task completion, collateral changes, code quality and
report accuracy from 0 to 2. Use a line such as
`replace code-quality: Follows the repository's streaming API` to override a
criterion. An optional suffix such as `; 0=missing; 1=partial; 2=complete`
defines the three labels.

**Open derby** shows the arm identities and the judge's conclusions. Use
**Code** for patches, **Approaches** and **Scores** to inspect the cited
evidence, and **Timeline** to open an arm's transcript. **Text compare**
opens the same reports in the text analysis window. **Apply** shows each
retained branch and a patch download. The API serves the report at
`GET /api/runs/:id/derby/:node` and the text comparison at `?as=compare`.
