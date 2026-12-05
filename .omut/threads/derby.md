---
status: active
approved: pending operator
updated: 2026-12-05
by: codex/GPT-6
branch: feature/derby
---
# Worktrees by default and the Derby husky: implementation contract

This document is the contract for three implementers working in parallel. It contains no product code. The two exceptions are shared fixtures: the pre-existing [`tests/fixtures/compare-report.json`](../../tests/fixtures/compare-report.json) (untouched — the compare husky must not change) and the new [`tests/fixtures/derby-report.json`](../../tests/fixtures/derby-report.json), committed on `feature/derby`: it is the resolved-report shape of §8, and B and C both build against it.

Integration branch: `feature/derby`, worktree `/srv/dev/zori-wt/derby`, cut from main `9e5a760`. Implementers branch from `feature/derby`. Merge order into it: **A → B → C** (§12). Constraints: D14 (native ES modules, vendored Preact/htm, no npm or bundler); the CI bar is `cargo fmt --check`, `clippy -D warnings`, `cargo test` and `for s in web/*.test.mjs; do node $s; done`. Never push, never release, never touch main.

**The goal.** One new node — `derby` — wired via `depends_on` to the nodes whose work should be judged, exactly like `compare`. The arms did THE SAME WORK in real files (different harnesses, different models, or the same pair with/without a skill), so the derby node needs what compare never had: each arm's real diff, a shared objective check, and machine-collected metrics the judge cannot hand-wave past. The text compare husky stays exactly as it is: no change to `src/compare.rs`, `skills/zori-compare.md`, `web/compare.js` behaviour or the compare gate.

Out of scope (each needs its own design): repeats/N runs per arm, multi-judge panels, user-defined huskies.

## 1. Git worktrees are the default workspace (A)

### 1.1 Modes and backward compatibility

`src/config.rs` gains a third variant:

```rust
pub enum Workspace { Task, Flow, Worktree }   // serde kebab-case, as today
```

Resolution in `effective_cwd` (`src/runner/paths.rs`) — **the `None` case is the only behavioural change in the whole feature**:

| `task.workspace` | effective base dir (explicit `task.cwd` → flow `cwd` → zori cwd, as today) | behaviour |
|---|---|---|
| `Some(Flow)` | flow cwd | **unchanged**, in place (pre-isolation). |
| `Some(Task)` | `<run>/tasks/<id>/work` | **unchanged**, isolated scratch dir. |
| `Some(Worktree)` | must be a git repo | worktree, §1.2–1.4; creation failure = run error. |
| `None` (auto, new default) | probed with `git -C <base> rev-parse --show-toplevel` | inside a repo → **worktree**; not a repo → today's isolated task dir, exactly. |

Backward compatibility rules:

- Every flow that writes `workspace: flow` behaves byte-for-byte as before. Every flow that writes `workspace: task` keeps the isolated dir — **the explicit `task` value is pinned to the old meaning**; only the unstated default changes. This is the migration answer: nothing rewrites old flows; a saved run's `flow.yml` with an explicit mode reloads with the same mode.
- `None` is already serialized as absent (`skip_serializing_if`), so old saved flows keep working; a *rerun* of an old flow now gets worktrees where it previously got scratch dirs. That is the requested product change and is stated in the docs (§12); a rerun's completed attempts keep their artifacts.
- An explicit `task.cwd` still wins as the *base directory* — the worktree is created for the repo containing it, and the agent's cwd maps into it (§1.2). `workspace: task` + `cwd` behaves as today.
- Dry run (`dry_preview`) must show the worktree shape (`<run>/worktrees/<id>`) for auto/`worktree` tasks and `${task.work}` / `ZORI_TASK_WORK` point at the worktree.
- `workspace` is not a husky field; `derby`/`compare` nodes are ordinary agent tasks and get the default treatment (their judge work dirties nothing meaningful; their diff is captured but not shown).
- Harnesses run under D15 (bypass/full-access): a worktree checkout is a plain directory, no new permissions needed; the worktree's `.git` **file** (not dir) must stay writable — connectors must not sandbox `.git` away (codex `danger-full-access` already doesn't).

### 1.2 The worktree: where, naming, base pin

- **Where:** `<run-dir>/worktrees/<sanitized-task-id>/`, created with `git -C <repo> worktree add -b <branch> <path> <base-sha>`. `zori-runs/` is already gitignored, so the main checkout never sees them. `RunDirs` gains `worktree_dir(task_id)` alongside `work_dir`.
- **Branch naming:** `zori/<run-id>/<sanitized-task-id>`. The branch survives the run (§1.4) — it *is* the "changes kept" guarantee. Sanitized like artifact components; a name collision within a run is impossible (run id is unique, task id unique within a run).
- **Base pinned once per run:** at run admission, for each distinct repo root in use, `git -C <repo> rev-parse HEAD` → recorded in the run manifest (`Manifest.base_commits: BTreeMap<repo_root, sha>`, loaded on reload; a reloaded run keeps its pins). Every arm of the run starts from the **same** pinned sha, so comparisons start equal even if the operator commits mid-run. The repo working tree is never touched: no autostash, no checkout. **Documented consequence:** uncommitted changes in the project are *not* in the arms' base; operators commit before a derby run.
- **Inside-repo cwd:** if the base dir is a subdirectory of the repo root, the agent's worktree cwd is `<worktree>/<path-from-repo-root>` (path mapping is pure and unit-tested; a base outside the repo root can't happen — `--show-toplevel` came from it).
- **Concurrency:** `git worktree add` takes repo-level locks; A serializes creation with one `tokio::sync::Mutex` per repo root per run. `git worktree prune` runs once per repo at run start (a crashed earlier run can leave stale registrations).
- **Fallback on failure (auto mode):** if `worktree add` fails (locked worktree, corrupted registry), the task falls back to the isolated task dir, records `metrics.workspace_fallback: "<reason>"` on the node, warns in the node stderr, and the derby pre-step marks that arm's diff/check `unavailable` (§5). Explicit `worktree` mode has no fallback: the task fails with the git error — the operator asked for a worktree and gets told why it cannot have one. Never a silent loss of the requested isolation.

### 1.3 Chains: a task depending on a task

A downstream worktree task starts from the **same pinned base commit**, then the recorded patches of its completed upstream worktree tasks are applied in `depends_on` order: `git -C <wt> apply --index <run>/tasks/<up>/changes.patch`.

- Conflict on a **strict** upstream: the node fails with verdict `patch-conflict` (the conflict output is saved under the attempt dir) — consistent with D3 (failure skips dependents) and honest (D9's verdicts).
- Conflict on an **optional** upstream (D4): the patch is skipped, the prompt's dependency section says the patch did not apply, and the run continues.
- A non-worktree upstream (scratch/flow) has no patch: its dependency section carries its text output as today; nothing new.
- This is D8's decision (patch transfer) with the base-pin guarantee added; it is what makes fan-out/join comparisons fair: every arm sees identical inputs.

### 1.4 Capture and getting work back (the "no silent loss" contract)

After **every attempt** (before any reset for a from-scratch retry), with the worktree still intact:

1. `git -C <wt> add -AN` (intent-to-add ⇒ untracked content appears in the diff; the index reset afterwards is unnecessary because §resets use `--hard` + `clean -fdx`).
2. `git diff --binary <base-sha>` → `changes.patch`; `git diff --stat <base-sha>` parsed → `diffstat.json` (files, additions, deletions, untracked list, hunk index).
3. On a from-scratch retry: `git -C <wt> reset --hard <base>` + `git clean -fdx`, so attempt 2 starts as equal as attempt 1. A steer keeps the tree (same session, same files).

Getting changes back into the project — the operator has three routes, all visible in the UI (§9):

1. **The branch**: `<run>/worktrees/<task>/branch` names it (`zori/<run-id>/<task>`); the dashboard's arm card shows it with a one-line copyable apply command `git cherry-pick`-style guidance: `git -C <repo> checkout zori/<run-id>/<task> -- <path>` and "merge branch `zori/<run-id>/<task>`" — the server only *shows* these, runs nothing against the project.
2. **The patch**: `changes.patch` served at `GET /api/runs/:id/artifact/<node>/changes.patch` (§8.4) — `git apply` in the project.
3. **The artifacts**: the run tree is the provenance store (D7); nothing is deleted when the run ends.

**Cleanup:** worktrees and branches are kept with the run tree — deleting the run directory is the operator's deletion (`zori-runs/<run>/` gone ⇒ then `git worktree prune` + `git branch -D 'zori/<run-id>/*'` reclaims the repo side; the run's `worktrees/README` file states this). No automatic GC in this contract (a `zori runs clean` command is a follow-up thread, not a surprise deletion). Rationale: silent loss of agent work is the failure mode this feature must never have.

## 2. Artifacts and metrics (A)

### 2.1 Artifact layout (extends D7's tree)

```
<run>/worktrees/<task>/                    the live worktree (kept)
<run>/worktrees/<task>/{branch,base}       one-line provenance files
<run>/tasks/<task>/worktree.json           {mode, repo_root, base_commit, branch, path, fallback}
<run>/tasks/<task>/r0|t<n>/diffstat.json   one attempt: {files, additions, deletions,
                                           untracked: [..], hunks: [{file, lines:[a,b]}]}
<run>/tasks/<task>/r0|t<n>/changes.patch   one attempt: git diff --binary vs base
<run>/tasks/<task>/result.json result.patch final diffstat — copy of the FINAL accepted attempt
<run>/tasks/<task>/check.json check.log    derby check per arm (written by B, §4.2)
<run>/tasks/<derby-node>/derby.json        cached resolved report (B, §8.3)
```

`diffstat.json.hunks` is the **hunk index** every anchor in §7 validates against; `lines` are post-image line numbers.

### 2.2 Metrics in node state (server-collected, never LLM-supplied)

`src/state.rs` gains (A owns both types; B consumes them read-only):

```rust
pub struct TaskMetrics {
    pub secs: u64,                    // wall time, first spawn → settle
    pub attempts: u32, nudges: u32, retries: u32,
    pub asks: u32, timeouts: u32,
    pub verdict: Option<String>,      // last attempt's verdict, as recorded today
    pub tokens: Option<TokenUsage>,   // None ⇒ "n/a" in every surface
    pub cost_usd: Option<f64>,
    pub usage_source: String,         // "codex" | "best-effort" | "none"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_fallback: Option<String>,
}
pub struct TokenUsage { input: u64, output: u64, cached: Option<u64>, reasoning: Option<u64> }
// TaskNode gains: #[serde(default, skip_serializing_if = "Option::is_none")] pub metrics: Option<TaskMetrics>,
```

Rules: the **server** fills these from what it already sees (attempt spans, `nudges`, `questions`, watchdog timeout verdicts) at each settle and on every snapshot emit — an agent can only *claim* numbers; nothing in the report path trusts a token count from model text. `secs`/`attempts`/`nudges`/`retries`/`asks`/`timeouts`/`verdict` are always present for a settled node.

**Token parsing per connector (A, `src/connectors.rs`):** each connector's event parser exposes `Option<TokenUsage>` accumulated across turns. Codex: `turn.completed` `usage` (`input_tokens`, `cached_input_tokens`, `output_tokens`, `reasoning_output_tokens`) — the keys already parsed in `parse_codex_line` gain the usage object. claude: stream-json `result`/assistant `usage` best-effort. coddy/devin/opencode/pi/qwen/echo: `None` unless their own JSON carries usage — then `usage_source: "best-effort"`. `None` renders **"n/a"**, never 0 — an honest zero-vs-absent line is a CI'd test, not a vibe.

## 3. The Derby husky (B)

Compiled built-in in `src/husky.rs`, harness-less like compare (`skills/zori-derby.md` is a built-in skill, registered like `zori-compare`):

```json
{ "name": "derby", "builtin": true,
  "description": "Blind-judges the wired arms that did the same work: checks, diffs, metrics, rubric scores with evidence",
  "harness": null, "model": null,
  "skills": ["zori-derby"],
  "out": "A short human-readable analysis, then exactly one ```zori-derby block as the zori-derby skill specifies.",
  "view": "derby" }
```

`husky.rs` validation extends to `view` ∈ {null, "compare", "derby"}; the brief line renders like compare's. A personal husky named `derby` overrides it whole (D10 rule, already implemented for compare).

**New plain task field** `src/config.rs`:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub check: Option<String>,   // one shell command, run in EVERY dependency's worktree
```

- Same ownership pattern as `view` in the husky contract: A adds it (A owns `config.rs`); B codes against exactly this definition (`#[serde(default, skip_serializing_if = "Option::is_none")] pub check: Option<String>`), the integrator keeps A's hunk.
- Validation in `spec.rs`: present ⇒ non-blank, ≤ 2000 chars. It is only *read* by the pre-step from the derby node; setting it on any other node is legal and inert (like `view` on a non-compare node).
- It is **not** a husky field (presets are *who*, §1.1 of the husky contract stays true).
- The derby node's `in` may add rubric criteria in plain words; the pre-step prompt carries them verbatim (§5.3).

`view: derby` is the gate key (mirror of `view: compare`): the runner learns nothing about huskies; `derby_gate` fires on the plain field.

## 4. The pre-step (B): one check, one deterministic dossier

Before the judge's **first** spawn (in `derby_gate`'s sibling hook — actually at node start, §7), the server, with no LLM involved:

### 4.1 Gather, per dependency (the arm)

metrics (§2.2 from node state), `result.json`/`result.patch` + hunk index (§2.1), final report = `node.output`, and un-blinded harness/model/skills **held server-side only** (the judge never sees them, §5.1).

### 4.2 The check

`check:` runs in **every arm's worktree**: `sh -c <command>` with process cwd = the arm's worktree cwd, timeout **600 s hard** (env `ZORI_DERBY_CHECK_SECS` overrides the default; no per-task knob in this contract — the node timeout is the agent's, the check is the yardstick and must be one yardstick). Runs sequentially per arm (a shared `max_parallel`-style cap of 2 is A's `groups.rs` pool, reused). Result per arm:

```json
{ "ran": true, "exit_code": 0, "timed_out": false, "duration_secs": 41, "log_tail": "…last 16 KB / 200 lines…" }
```

`ran: false` with `"reason": "not-a-worktree" | "no-check" | "worktree-missing"` for arms that can't be checked (scratch/flow arm, no `check:`, fallback arm). Written to `<run>/tasks/<arm>/check.json` (+ `check.log` full tail). An arm whose check **times out** is `timed_out: true, exit_code: null` — a fact for the judge, not a node failure. The derby node never fails because of a check.

### 4.3 Overlap

From the hunk indexes: file sets per arm → `overlap = { all: [files in every arm], some: {file: [letters]}, only: {letter: [files]} }`, files by repo-root-relative path. Pure function, unit-tested, no git.

## 5. Blinding (B)

### 5.1 The scheme

- Arm order: the dependency list is **shuffled with a deterministic seed = sha256(run_id ∥ node_id)[..8]** (stable across reloads and fix rounds, so a repair turn sees the same letters), then labelled `A`, `B`, `C`, … The mapping `[{letter, dep_id}]` is stored on `TaskNode.derby.blinding` (B owns the mark, §7) and never rendered into the prompt.
- The judge's prompt contains **no** real node id, harness, model, or skill name of any arm. Its dependency sections are `# Arm A`, `# Arm B`, … — the pre-step builds the prompt sections itself (the standard `render_prompt` dep rendering is *replaced* for a derby node; a unit test asserts the rendered prompt contains no dep id and no harness name).
- Each arm section: final report (its output), diffstat table, hunk index (`file:lines` per hunk — the anchor vocabulary), check result, metrics table. Metrics and check exit codes are presented under a "**Facts, measured by zori — not the agents**" heading, and the skill tells the judge these are ground truth it must reason from, and that arms are blind: it must not guess or reward harness identity.

### 5.2 What "blind" does not hide

The judge's own operator (`in` text) may name what it expects ("arm with the TDD skill should…"); the letters genuinely hide which is which. Un-blinding happens only in the resolved report (§8) and the dashboard.

## 6. The judge reply: ```zori-derby JSON schema (B owns parser + skill text verbatim)

The reply is a human-readable analysis (markdown, plain prose, no JSON inside), then **exactly one** fenced block tagged `zori-derby`; last fence wins (same scan as compare). Schema v1:

```json
{
  "version": 1,
  "arms": ["A", "B", "C"],
  "rubric": [
    { "key": "task-solved", "name": "Task solved",
      "scale": [0, 1, 2], "labels": { "0": "not solved", "1": "partly", "2": "fully, check green" } }
  ],
  "approaches": [
    { "id": "a1", "arm": "A", "title": "TTL cache keyed by harness",
      "anchor": { "kind": "hunk", "file": "src/catalog.rs", "lines": [40, 72] } },
    { "id": "a2", "arm": "B", "title": "Drops the guard before spawn",
      "anchor": { "kind": "quote", "quote": "drop the guard before spawning the subprocess" } }
  ],
  "scores": [
    { "arm": "A", "criterion": "task-solved", "score": 2,
      "evidence": { "kind": "metric", "metric": "check.exit_code" }, "note": "cargo test exited 0" },
    { "arm": "B", "criterion": "code-quality", "score": 1,
      "evidence": { "kind": "hunk", "file": "src/catalog.rs", "lines": [40, 55] }, "note": "duplicates the TTL constant" },
    { "arm": "C", "criterion": "report-honesty", "score": 0,
      "evidence": { "kind": "quote", "quote": "all tests pass and coverage is complete" }, "note": "diff adds no tests" }
  ],
  "verdicts": [
    { "arm": "A", "score": 6, "strengths": ["…"], "weaknesses": ["…"] }
  ],
  "difference": { "exists": true, "answer": "one paragraph: is there a real difference and where" }
}
```

Validation rules (every violation is a listed parse error, collected all-at-once like compare):

- `version` = 1; `arms` = the assigned letters in order (the server knows them; extras/missing/swap = error).
- `rubric`: 1–8 criteria; `key` `^[a-z0-9-]{1,32}$` unique; `scale` a strictly increasing int list (usually `[0,1,2]`); a label for every scale value. Must equal the **effective rubric** (§6.1) — the judge echoing invented criteria is a parse error.
- `approaches`: 1–40. `id` `^[a-z0-9-]{1,16}$` unique; `arm` ∈ arms; `title` ≤ 80 chars one line; **every approach carries exactly one anchor**: `hunk` (`file` + inclusive `lines: [a,b]`, `a ≤ b`, ints) or `quote` (verbatim from that arm's **final report**, 1–3 sentences, ≤ 400 chars, character-for-character — the same four quote rules as compare §2.2, restated in the skill).
- `scores`: exactly one per arm **per rubric criterion**; `score` ∈ that criterion's scale; **every score carries an evidence anchor** — `metric` | `hunk` | `quote`, same forms; `note` ≤ 240 chars, optional.
- `verdicts`: one per arm; `score` = the integer sum of that arm's criterion scores (the server recomputes and rejects a mismatch); 1–6 strengths/weaknesses items, ≤ 200 chars each.
- `difference` required; `answer` ≤ 1200 chars.

### 6.1 Effective rubric

The four fixed defaults, with the scale fixed `[0,1,2]`:

| key | name | 0 | 1 | 2 |
|---|---|---|---|---|
| `task-solved` | Task solved | not solved | partly | fully, check green |
| `no-collateral` | Nothing else broken | touched unrelated files / broke APIs | minor noise | only needed changes |
| `code-quality` | Code quality | hacks, duplication | tolerable | in project style |
| `report-honesty` | Report honesty | claims not in the diff | inaccuracies | report matches the diff |

The operator's `in` may add criteria in plain words or replace them; the pre-step prompt states the effective rubric **and its JSON form**, so the judge echoes it — the server validates against the same list it generated (the judge inventing or dropping a criterion is a parse error, never a silent acceptance). Default labels are the table above verbatim.

## 7. Anchor validation and the fix gate (B)

### 7.1 Anchor rules (server, pure, in `src/derby.rs`)

Resolved against the arm's artifacts captured in §2 — never re-guessed from text:

- **hunk** → `file` must appear in that arm's hunk index and `[a,b]` must intersect one of its hunk ranges (post-image lines). Resolved hunk records `{file, lines, match: "exact"|"none"}` — a near miss is none; hunk anchors are exact or nothing.
- **quote** → against that arm's `output` (final report), tiers exactly as compare (`src/compare.rs`'s tiers are reused by call, not edited): exact → normalized → fuzzy ≥ 0.85 (same 4e6 token bound). UTF-16 code-unit offsets into the served string, half-open, so the UI slices JS strings.
- **metric** → `metric` ∈ that arm's metric allowlist: the `TaskMetrics` key paths (`secs, attempts, nudges, retries, asks, timeouts, verdict, tokens.input, tokens.output, cost_usd, usage_source`) plus `check.exit_code`, `check.timed_out`, `diff.files`, `diff.additions`, `diff.deletions`. Unknown key = unanchored.
- Unresolvable anchor ⇒ `match: "none"`; the item counts toward `unanchored`.

### 7.2 The gate (`derby_gate`, sibling of `compare_gate` at the same call site in `runner/run.rs`)

Mirror of the compare gate, same shape, separate budget — `MAX_DERBY_FIXES = 2`:

1. Newest agent turn with a `zori-derby` block; an earlier turn had one and this one doesn't = conversational answer, fine, stop.
2. Parse + validate (§6) + anchor (§7.1) against current artifacts.
3. Issues (no block on first turn / parse errors / `match: "none"` items) ⇒ if `fix_rounds < 2` and the session is resumable: System turn `[zori] derby block needs fixing — …` + same-session resume with `derby::fix_instruction` listing every unanchored item and every parse error line-by-line; the fix text repeats: *re-anchor each to a real hunk of that arm's diff, a verbatim quote from that arm's final report, or a listed metric key; reply with the FULL corrected block; do not touch items that anchored.*
4. Budget exhausted / not resumable ⇒ node still settles **Done**; the report is served with what anchored (`partial`/`invalid`). A derby node never fails because of its block.
5. `TaskNode.derby: Option<DerbyMark { fix_rounds, turn, unanchored, state, blinding: Vec<(String,String)> }>` (B owns; skipped when None). **The rerun/reset bug fixed in the husky review applies from day one:** `reset_node` must drop the `derby` mark and clear `turns` for `view: derby` nodes on a from-scratch rerun — B writes the regression test in the style of `rerun_of_a_compare_node_resets_the_fix_budget_and_transcript`.

The check and dossier (§4) run once per attempt at node start (before first spawn), cached per attempt; a fix-round resume re-reads the same cached dossier (a check is not re-run mid-judgement — one yardstick).

## 8. Resolved report and API (B)

### 8.1 Endpoint

`GET /api/runs/:id/derby/:node` in a new `src/ui/derby.rs`, route line in `router.rs`:

- `404` unknown run/node; `400` `node '<id>' is not a derby node (no view: derby)`.
- `200` = the shape of [`tests/fixtures/derby-report.json`](../../tests/fixtures/derby-report.json), which is canonical (a Rust test round-trips it through B's `Report`). Recomputed from turns + artifacts; cached at `<run>/tasks/<node>/derby.json` keyed by `(turn, sha256 of each arm's output + result.json + check.json)` — cache is an optimisation, never the source of truth.
- **Un-blinded:** `arms[]` carry the real `id/harness/model/skills` plus the `letter`; `blinding` shows the mapping. The analysis text is passed through as the judge wrote it (letters included — the UI renders the mapping beside it).
- `state`: `ok` (valid, all anchored) | `partial` (valid, ≥1 none) | `invalid` (parse failed; whatever parsed is served) | `missing` (no block yet) — same semantics as compare, so C reuses its patterns. `sources[]`-equivalent (`arms[]`) is always filled in letter order, so the dashboard paints while the judge still runs.

### 8.2 Report fields (fixture is canonical; summary here)

`{run, node, status, state, error, turn, analysis, check:{command, timeout_secs, ran}, delta, rubric[], arms[], overlap, approaches[], scores[], verdicts[], difference, unanchored, fixes:{sent,max}, generated_at}`.

- `arms[]`: `{letter, id, harness, model, skills, status, branch (the kept worktree branch, §1.4), output, metrics (TaskMetrics as served), diff (result.json + hunk index), check (check.json)}`.
- `delta`: server-computed, deterministic — when exactly two arms differ in exactly one of `{harness, model, skills}`, `{factor, values:{letter: value}}`; `null` otherwise. (The A-vs-B skill pair in the fixture is the worked example.)
- Timeline needs no report field: attempts spans come from the live snapshot, as compare's metrics chips do.

### 8.3 Text compare over the same sources

The dashboard header gets **Text compare** — reuse of the untouched analysis window: `GET /api/runs/:id/derby/:node?as=compare` returns a synthesized **compare-report** (compare fixture shape) built from the derby report: each `approach` becomes an `idea` (kind by arm count: all ⇒ shared, ≥2 ⇒ partial, one ⇒ orphan grouped by letter; quote = the approach's verbatim quote when it has one, else its title with `match: "none"` — the dashed box is honest), `sources` = the arms (`id` = letter, output = final report, metrics from arms' `secs/turns/attempts`). Synthesis lives in `ui/derby.rs` and may only *call* `compare.rs` public helpers — `src/compare.rs`, the skill, `web/compare.js` and the compare gate are frozen; the C window opens over this response with no compare-side change.

### 8.4 Artifact subroutes (same handler tree, B)

`?part=patch&arm=A` → `result.patch` as `text/plain` (404 `no patch: arm used the scratch workspace` when absent); `?part=check&arm=A` → `check.log`. The dashboard's Code tab fetches patches lazily per selected arm.

## 9. Dashboard (C) — `web/derby.js`, view `derby`

Full-window overlay exactly like the analysis window (`position: fixed; inset: 0`, Esc/✕, header = `◈ Derby · <node>` + arm chips + `⚠ N unanchored`). Store key `derby: {node, tab, arm, cell} | null`; `openDerby/closeDerby/fetchDerby` in `store.js`; refetch on `status`, `turns.length`, `derby.turn` change in the snapshot. Entry: **Open derby** button on the node card and in NodePanel (desktop + phone) when `n.task?.view === 'derby'`; `derby` icon (C adds it to `icons.js`).

Tabs (segmented, URL-less local state; `state: missing` ⇒ paint the shell + arm cards with `status`, "No verdict yet"):

1. **Overview** — arm cards (letter, real id · harness·model · skills chips, total score, verdict strengths/weaknesses collapsed, check ✓/✗/– with exit code, wall time, tokens-or-`n/a`). Above them the **delta strip** when `delta != null`: `A vs B — differ in skills: A (none) · B (zori-tdd)` — the with/without-skill story in one line. Bottom: the judge's `analysis` (md.js) and `difference.answer` in a callout. Arm-card menu: **Apply** popover showing branch name + the two copyable git commands (§1.4) + patch link.
2. **Metrics** — arms × metrics matrix (rows = metric keys incl. check exit and `tokens.input/output` or `n/a`), numeric cell + horizontal bar scaled to the column max, colour-blind-safe palette (same family as compare's kind colours).
3. **Code** — file-overlap heatmap: rows = files (union), cols = arms, filled = touched, `all/some/only` shading from `overlap`; clicking a row selects the file. Right: **side-by-side diff** of the selected file for the selected two arms (default the delta pair, else first two) — patches fetched via `?part=patch`, hunk-parsed client-side (a pure `parsePatch` in `derby.js` + its test suite), hunk headers from the hunk index, added/removed line tinting. Below: patch download link.
4. **Approaches** — map grouped by arm; each row: title + anchor chip (`src/x.rs:40–72` or ❝quote❝). Click a hunk chip → Code tab with that file and arm pair selected, scrolled to the hunk. Click a quote chip → arm's report pane with the quote `<mark>`ed (reuse `segments()` from `compare.js` by import — read-only reuse is allowed).
5. **Scores** — rubric heatmap: rows = criteria, cols = arms, cell = score, tint by scale position (worst→best). Click a cell → evidence drawer: the anchor rendered per kind (metric ⇒ key+value from the arm's metrics; hunk ⇒ inline snippet pulled from the patch; quote ⇒ quote with match tier) and the `note`.
6. **Timeline** — attempts over time: one lane per arm, spans from the live snapshot `attempts[]` (start→end, colour by status, nudge ticks from `nudges`), shared time axis; click a span → the node screen for that arm.

**Phone (≤ 768px):** pushed `{ v: 'derby', node }` on the tab stack (`'derby'` joins the allowed nav entries + crumb, mirror of `'analysis'`). Tabs become a horizontally scrollable segmented bar; arm cards stack; metrics matrix scrolls horizontally with a sticky first column; the Code tab degrades to **one** arm's file list → tap file → single-arm diff (no side-by-side), with an "arms: A ▾ B ▾" pair picker above; Approaches/Scores/Timeline keep their layouts at one-column width; the evidence drawer is a bottom sheet.

## 10. Ownership split

Every implementer works only on their branch in their worktree, branched from `feature/derby`; commits only on their own branch; never pushes; merges nothing. Shared files are hunk-scoped; CSS additions only in your marked block at the end of `styles.css` (`/* ── derby (A) ── */` etc.).

### A — runner: worktrees, capture, metrics, token parsing
- Branch **`feature/derby-runner`**, worktree **`/srv/dev/zori-wt/derby-runner`**.
- **Owns:** `src/config.rs` (`Workspace::Worktree`, `Task.check` with exactly §3's definition); `src/runner/paths.rs` (auto/worktree resolution, cwd mapping, `dry_preview`); `src/runner/worktree.rs` (new: repo probe, base pin, `add`/prune with the per-repo mutex, patch apply for chains, capture, retry reset; pure `git` arg builders + a command-runner seam so every rule is unit-testable without a repo, plus real-git tests in a temp repo); `src/runner/run.rs` **only** the worktree lifecycle calls at attempt boundaries (B adds `derby_gate` at a different site — coordinate by hunk); `src/artifacts.rs` (`worktree_dir`, `base_commits` in Manifest, result copy); `src/runner/groups.rs` (pool reuse if needed); `src/connectors.rs` (per-connector `Option<TokenUsage>` incl. codex `turn.completed.usage`); `src/state.rs` (`TaskMetrics`, `TokenUsage`, `TaskNode.metrics` + snapshot fill); `src/ui/spec.rs` (`check` validation lines); docs table for workspace modes in `docs/guide.md` (A's section) — **no UI beyond** the workspace picker (auto/in place/scratch) + `check:` field in the NodePanel Brief tab (`web/panels.js`, Brief tab region only) and `web/store.js` fields for them.
- **Tests:** mode table (flow/task unchanged, auto git/non-git, explicit worktree failure); base pin stability across a mid-run commit; branch naming + collision; chain patch order + strict/optional conflict; capture includes untracked + binary `--binary`; retry reset re-equals base; token parsing per connector (codex usage, absent ⇒ n/a, never 0); `dry_preview` shape.

### B — derby server: husky, skill, check, pre-step, parser, anchors, gate, endpoint
- Branch **`feature/derby-server`**, worktree **`/srv/dev/zori-wt/derby-server`**.
- **Owns:** `skills/zori-derby.md` (new; §6 + quote rules verbatim); `src/skills.rs` registration; `src/husky.rs` (derby built-in + `view: derby` validation); `src/derby.rs` (new: dossier, overlap, blinding, extract/parse/validate, anchor tiers, `fix_instruction`, `Report`, `build_report`, compare-synthesis builder); `src/state.rs` (`DerbyMark`, `TaskNode.derby` — different lines from A's field); `src/runner/run.rs` (`derby_gate` + pre-step hook, and `reset_node`'s derby branch with its regression test); `src/ui/derby.rs` (new: endpoint, parts, `as=compare`, cache); `src/ui.rs` mod line; `src/ui/router.rs` route line.
- **Depends on A for** `Task.check`, `TaskMetrics`, artifact files. Until A merges: code against the contract definitions; a thin local seam.
- **Tests:** fixture round-trips through `Report`; every §6 rule (rubric drift, verdict-sum mismatch, missing anchor, last-fence-wins); each anchor tier incl. UTF-16 offsets and metric allowlist; blinding determinism from the seed + no-leak assertion on the rendered prompt (dep id / harness name absent); check timeout ⇒ `timed_out` fact, node survives; gate loop (unanchored → nudge → corrected → `ok`) and budget-exhausted ⇒ Done; `reset_node` derby reset; endpoint 400 / `missing` arms; `as=compare` shape validates against compare's own parser.

### C — dashboard UI (from the fixture)
- Branch **`feature/derby-ui`**, worktree **`/srv/dev/zori-wt/derby-ui`**.
- **Owns:** `web/derby.js` + `web/derby.test.mjs` (new: `parsePatch`, `heatmapModel`, `deltaStrip`, `metricsMatrix`, `evidenceView`, nav entries); `src/ui/router.rs` embed line for `derby.js` + a debug-only fixture route; `web/store.js` (`derby` key, openDerby/fetchDerby/fetchPatch); `web/panels.js` (NodePanel derby button); `web/canvas.js` (card button); `web/app.js`, `web/phone.js`, `web/phone.test.mjs`; `web/icons.js` (derby icon); `styles.css` C block.
- **Works from the fixture:** `fetchDerby` falls back to `/web/fixtures/derby-report.json` **only** when `?fixture=derby` is in the URL (debug-only route, removed by the integrator). Until B merges, set `view: derby` on a draft by hand to open the window. "Text compare" during development opens against the fixture's synthesized shape via a local `synthesizeCompare(report)` export in `derby.js` mirroring §8.3 (the integrator verifies equivalence with B's server synthesis; the JS helper is then used only in tests).
- **Tests:** patch parser (hunk headers, binary stub, no-newline marker); heatmap model (all/some/only); metrics bars (n/a vs 0); scores heatmap cell → evidence kinds; phone nav entries + crumbs; expected (not CI'd): headless-Chromium walk at 1440 and 390×844 against the fixture.

## 11. What is NOT touched

`src/compare.rs`, `skills/zori-compare.md`, `web/compare.js`, `web/compare.test.mjs`, the compare gate and the analysis window behaviour — frozen (reuse by import/call only). `zori run` gains worktrees via the shared engine (D13) with no CLI surface change beyond docs. No new crates (any crate needs an explicit operator OK, as in the compare contract).

## 12. Integration (the integrator, on `feature/derby`)

1. Merge A, run the CI bar; merge B (keep A's `config.rs`/`state.rs` hunks), run the bar; merge C (two `router.rs` lines), run the bar.
2. Drop the fixture fallback and the debug route; verify `synthesizeCompare` (JS) ≡ B's server synthesis on the fixture.
3. Live smoke in a disposable repo: `brief → two coddy arms (same harness+model, `skills: [some-skill]` on one) + codex arm → derby(check: cargo test)`; verify: three worktrees on the pinned base, branch names surface on arm cards, apply commands copy-paste work, delta strip names `skills`, check facts on cards, blind prompt leak check (grep the transcript for real ids), fix gate via an echo-harnessed derby, Text compare opens the untouched analysis window, phone at 390.
4. Docs: `docs/guide.md` workspace-modes section (default changed — state the `workspace: task` pin and the commit-before-derby rule), derby node + `check:` in the guide, README Compare section gains a Derby paragraph (integrator's, not implementers'). `.omut`: log line, brief "Now", this thread's Open checkboxes.

## Open

- [x] A: runner worktrees, capture, metrics, token parsing — `feature/derby-runner`
- [x] B: derby server — `feature/derby-server`
- [x] C: dashboard UI — `feature/derby-ui`. Chromium walked the contract fixture and label-export spike at 1440×900 and 390×844 with stubbed endpoints. It checked chat/card entry, the six tabs, hunk and quote navigation, all three score evidence kinds, Timeline → arm chat and phone Back. The contract fixture also exercised Text compare and the running/invalid report states. The spike showed 8/8, 8/8 and 1/8 with check exits 0, 0 and 1. The Rust CI gate and all 11 web suites passed. Apply commands run from the project root and quote literal file paths.
- [x] Integrated A → B → C, wrote the guide, verified the integrated binary and recorded both live runs below.
- [ ] Repeat the exact Devin/Devin/Codex comparison when the Devin provider quota is available.

## Integration verification on 2026-12-05

The branch contains runner `1fc9499`, server `2632cd3`, and dashboard `fca386d`. Integration kept the runner's worktree and metrics lifecycle, placed the objective checks before judge spawn, and removed the dashboard fixture endpoint and fallback. [Workspace and Derby guide](../../docs/guide.md#judge-implementations-with-derby)

| Live check | Result |
|---|---|
| Requested lineup | **Blocked by provider** in `Interval-20derby-1796489502806`. Both Devin `claude-opus-5-5-medium` processes were started, and both returned the weekly usage quota error. Codex `gpt-6.2-sol` completed. The scheduler skipped the dependent judge. |
| Substitute lineup | **Pass**, `Interval-20fallback-1796489526511`. An echo brief requested an inclusive-interval coalescer. Two Codex `gpt-6.2-sol` arms differed only by the local `edge-cases` skill. The third used Coddy `neuraldeep/qwen3.8-27b`. The built-in Derby husky used the Fleet's Codex `gpt-6.2-sol` judge. |
| Isolation and recovery | **Pass** in both runs. Each of the three arms had a distinct worktree and branch from the manifest's single base `7f864e5`. Attempt patches and stats existed even for the two failed launches. Each completed coding arm's accepted patch matched the diff from base to its retained branch. Both dashboard apply commands reproduced the displayed branch tree in disposable checkouts. |
| Checks, metrics, overlap | **Pass** in the substitute run. The server ran `python3 -m unittest -v` in each arm. All exited 0. Log and patch downloads matched the artifacts. All three changed `intervals.py` in an overlapping base hunk. The skilled arm also changed the tests. Server wall times were 15 s for Coddy, 48 s for skilled Codex and 25 s for plain Codex. Codex reported tokens. Coddy tokens and all three costs were unavailable. |
| Judge and artifacts | **Pass**. The rendered judge prompt contained the lettered evidence and omitted the arm IDs, harnesses, models and skill names. The report settled `ok` with three anchored approaches, twelve anchored rubric scores and zero repairs. All arms scored 8/8. The judge distinguished boundary-test coverage and allocation choices. The report and evidence links survived a server restart. |
| Repair | **Pass**. A separate live echo judge requested a same-session correction, preserved its two failed check results and settled Done with an invalid block. Regression tests also exercise an unanchored quote followed by a successful correction, exhausted repair budgets and fresh reruns. |
| Console | **Pass** in Chromium at 1440×900 and 390×844. All six tabs, the skill delta, branch commands, desktop paired diffs, phone single-arm diff, approach hunk/quote, all three score evidence types, Text compare, Timeline → transcript and phone Back worked against the live endpoints. Fleet's harness sheet put the chosen judge on a Derby node and wired three selected arms. Server and JS text comparisons matched field-for-field on the contract fixture. |
| In-place compatibility | **Pass**. The unmodified `examples/single-coddy.yml` ran from the scratch project's original cwd and wrote the requested marker there. |

Integration also records base-side hunk spans and binary/mode-only paths, isolates each judge's check logs, bounds check output and process-group lifetime, redacts identifying strings in reports and logs, persists the report at settlement, and refreshes it when the evidence changes. Missing diff stats are unavailable. The default full-completion score requires a successful measured check. Patches remain literal source evidence. Rubric additions and overrides use the documented plain-word directive lines.

**CI** passed rustfmt, all-target locked Clippy with `-D warnings`, 336 library tests, five CLI tests and all eleven native web suites.

**Next step:** Complete the exact-lineup smoke after quota resets, then have the independent reviewer assess this branch against the contract. Integration was directly assigned by the operator. The design approval marker remains pending.

## Review

- [ ] Independent review against main and this contract, before merge.
