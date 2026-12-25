import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import {
  DERBY_TABS, METRIC_ROWS, ArmCard, applyCommands, armColor, armFiles, armTitle, checkState, deltaStrip, diffBlocks, evidenceView, fileDiff, findHunk,
  heatmapModel, hunkLines, hunkRange, maxScore, metricValue, metricsMatrix, normalizeReport, pairWith, parsePatch, patchUrl, scoreTint, synthesizeCompare, timelineModel,
} from './derby.js';
import { html, render } from './vendor/preact-htm.js';
import { groupIdeas, segments } from './compare.js';
import { S, set, openDerby, closeDerby, fetchDerby, fetchPatch, openDerbyCompare, fetchCompare } from './store.js';
import { crumbLabel, initialPhoneNav, normalizePhoneNav, phonePushNav, phonePopNav, phoneTop, openPhoneNode } from './phone.js';

const fixture = JSON.parse(readFileSync(new URL('../tests/fixtures/derby-report.json', import.meta.url)));
const byLetter = (letter) => fixture.arms.find((a) => a.letter === letter);

// The label-export derby spike: real `git diff` output, its hunk catalog and a token count the CLI never reported.
const SPIKE_A = `diff --git a/labels.py b/labels.py
index ac3cd6e..6f2100f 100644
--- a/labels.py
+++ b/labels.py
@@ -5,4 +5,12 @@ from collections.abc import Iterable
\x20
 def export_labels(labels: Iterable[str]) -> str:
     """Format a sequence of labels for one export cell."""
-    return ", ".join(labels)
+    seen = set()
+    ordered = []
+    for raw in labels:
+        label = raw.strip()
+        key = label.casefold()
+        if label and key not in seen:
+            seen.add(key)
+            ordered.append(label)
+    return ", ".join(ordered)
diff --git a/test_labels.py b/test_labels.py
index 69a7ba4..01f08b7 100644
--- a/test_labels.py
+++ b/test_labels.py
@@ -9,3 +9,7 @@ class LabelTests(unittest.TestCase):
\x20
     def test_empty_export(self):
         self.assertEqual(export_labels([]), "")
+
+    def test_first_spelling_wins(self):
+        labels = iter([" Delta ", "Straße", "straße ", "STRASSE", " "])
+        self.assertEqual(export_labels(labels), "Delta, Straße")
`;
const SPIKE_B = `diff --git a/labels.py b/labels.py
index ac3cd6e..721ae03 100644
--- a/labels.py
+++ b/labels.py
@@ -5,4 +5,9 @@ from collections.abc import Iterable
\x20
 def export_labels(labels: Iterable[str]) -> str:
     """Format a sequence of labels for one export cell."""
-    return ", ".join(labels)
+    unique = {}
+    for raw in labels:
+        label = raw.strip()
+        if label:
+            unique.setdefault(label.casefold(), label)
+    return ", ".join(unique.values())
diff --git a/test_folding.py b/test_folding.py
new file mode 100644
index 0000000..b1fe74b
--- /dev/null
+++ b/test_folding.py
@@ -0,0 +1,11 @@
+import unittest
+
+from labels import export_labels
+
+
+class FoldingTests(unittest.TestCase):
+    def test_blank_and_repeated_labels(self):
+        self.assertEqual(export_labels([" ", " Kiwi", "KIWI ", "Fig"]), "Kiwi, Fig")
+
+    def test_full_case_fold(self):
+        self.assertEqual(export_labels(["Straße", "STRASSE"]), "Straße")
`;
const SPIKE_C = `diff --git a/README.md b/README.md
index 0396f42..868fc49 100644
--- a/README.md
+++ b/README.md
@@ -1,4 +1,3 @@
 # Desk exports
\x20
 Run the exporter once per queue.
-Use UTF-8 when saving the CSV.
diff --git a/labels.py b/labels.py
index ac3cd6e..e07aa88 100644
--- a/labels.py
+++ b/labels.py
@@ -5,4 +5,9 @@ from collections.abc import Iterable
\x20
 def export_labels(labels: Iterable[str]) -> str:
     """Format a sequence of labels for one export cell."""
-    return ", ".join(labels)
+    result = []
+    for raw in labels:
+        label = raw.strip()
+        if label and label.lower() not in [item.lower() for item in result]:
+            result.append(label)
+    return ", ".join(result)
diff --git a/test_labels.py b/test_labels.py
index 69a7ba4..475bb06 100644
--- a/test_labels.py
+++ b/test_labels.py
@@ -9,3 +9,6 @@ class LabelTests(unittest.TestCase):
\x20
     def test_empty_export(self):
         self.assertEqual(export_labels([]), "")
+
+    def test_trim_and_deduplicate(self):
+        self.assertEqual(export_labels([" Bug ", "bug", "", "Docs"]), "Bug, Docs")
`;
const HAND = [
  'diff --git a/new.rs b/new.rs', 'new file mode 100644', 'index 0000000..3333333', '--- /dev/null', '+++ b/new.rs',
  '@@ -0,0 +1,2 @@', '+pub fn x() {}', '+pub fn y() {}', '\\ No newline at end of file',
  'diff --git a/old.bin b/old.bin', 'deleted file mode 100755', 'index 4444444..0000000', 'Binary files a/old.bin and /dev/null differ',
  'diff --git a/img.png b/img.png', 'index 5555555..6666666 100644', 'GIT binary patch', 'literal 12', 'Kme@?~0000000000000', '',
  'diff --git a/from.txt b/to.txt', 'similarity index 100%', 'rename from from.txt', 'rename to to.txt',
  'diff --git "a/caf\\303\\251.md" "b/caf\\303\\251.md"', 'index 111..222 100644', '--- "a/caf\\303\\251.md"', '+++ "b/caf\\303\\251.md"',
  '@@ -3 +3 @@', '-old', '+new',
  'diff --git a/s p/a ce.txt b/s p/a ce.txt', 'index 000..111 100644', '--- a/s p/a ce.txt', '+++ b/s p/a ce.txt',
  '@@ -1,2 +1,2 @@', ' one', '-two', '+deux',
  'diff --git a/gone.md b/gone.md', '--- a/gone.md', '+++ /dev/null', '@@ -4,2 +3,0 @@', '-line four', '-line five',
].join('\n');
const spikeArm = (letter, patch, extra = {}) => ({ letter, id: 'arm-' + letter, harness: 'codex', model: 'sample-model-1', skills: [], status: 'done', branch: `zori/spike/arm-${letter}`,
  output: 'Kept the first trimmed spelling in an ordered list. A separate set tracks folded keys.\n', check: { ran: true, exit_code: 0, timed_out: false, duration_secs: 1, log_tail: 'OK' },
  metrics: { secs: 63, attempts: 1, nudges: 0, retries: 0, asks: 0, timeouts: 0, verdict: 'done', tokens: { input: 4810, output: 620, cached: null, reasoning: null }, cost_usd: null, usage_source: 'none' },
  diff: { files: 2, additions: 13, deletions: 1, untracked: [], hunks: [] }, ...extra });

test('parsePatch reads hunk headers, line numbers and file flags from real git diffs', () => {
  const { files } = parsePatch(SPIKE_A);
  assert.deepEqual(files.map((f) => [f.path, f.oldPath, f.newPath, f.added, f.deleted, f.binary, f.renamed, f.hunks.length]), [
    ['labels.py', 'labels.py', 'labels.py', false, false, false, false, 1],
    ['test_labels.py', 'test_labels.py', 'test_labels.py', false, false, false, false, 1],
  ]);
  const h = files[0].hunks[0];
  assert.deepEqual([h.raw, h.heading, h.oldStart, h.oldLen, h.newStart, h.newLen], ['@@ -5,4 +5,12 @@ from collections.abc import Iterable', 'from collections.abc import Iterable', 5, 4, 5, 12]);
  assert.deepEqual(h.lines.slice(0, 4).map((l) => [l.kind, l.text, l.oldNo, l.newNo, l.noNewline]), [
    ['ctx', '', 5, 5, false], ['ctx', 'def export_labels(labels: Iterable[str]) -> str:', 6, 6, false],
    ['ctx', '    """Format a sequence of labels for one export cell."""', 7, 7, false], ['del', '    return ", ".join(labels)', 8, null, false],
  ]);
  assert.equal(h.lines.length, 13);
  assert.deepEqual([h.lines.at(-1).kind, h.lines.at(-1).newNo, h.lines.at(-1).text], ['add', 16, '    return ", ".join(ordered)']);
  assert.deepEqual(files[1].hunks[0].lines.slice(3).map((l) => l.newNo), [12, 13, 14, 15]);
  assert.equal(files[1].hunks[0].lines[5].text.includes('Straße'), true);
  assert.equal(parsePatch('').files.length, 0);
  assert.equal(parsePatch(undefined).files.length, 0);
});

test('parsePatch handles new, deleted, binary, renamed, quoted and space-bearing files plus the no-newline marker', () => {
  const { files } = parsePatch(HAND);
  const [fresh, gone, image, moved, cafe, spaced, removed] = files;
  assert.deepEqual([fresh.path, fresh.oldPath, fresh.newPath, fresh.added, fresh.newMode], ['new.rs', null, 'new.rs', true, '100644']);
  assert.deepEqual(fresh.hunks[0].lines.map((l) => [l.kind, l.newNo, l.oldNo, l.noNewline]), [['add', 1, null, false], ['add', 2, null, true]]);
  assert.deepEqual([gone.path, gone.deleted, gone.oldMode, gone.binary, gone.hunks.length], ['old.bin', true, '100755', true, 0]);
  assert.deepEqual([image.path, image.binary, image.hunks.length, image.index], ['img.png', true, 0, '5555555..6666666 100644']);
  assert.deepEqual([moved.path, moved.oldPath, moved.renamed], ['to.txt', 'from.txt', true]);
  assert.deepEqual([cafe.path, cafe.oldPath, cafe.hunks[0].oldStart, cafe.hunks[0].oldLen, cafe.hunks[0].newLen], ['café.md', 'café.md', 3, 1, 1]);
  assert.deepEqual(cafe.hunks[0].lines.map((l) => l.kind), ['del', 'add']);
  assert.deepEqual([spaced.path, spaced.hunks[0].lines.map((l) => [l.kind, l.oldNo, l.newNo])], ['s p/a ce.txt', [['ctx', 1, 1], ['del', 2, null], ['add', null, 2]]]);
  assert.deepEqual([removed.oldPath, removed.newPath, removed.hunks[0].lines.map((l) => l.oldNo)], ['gone.md', null, [4, 5]]);
  assert.equal(files.length, 7);
  const binary = parsePatch('diff --git a/asset name.bin b/asset name.bin\nGIT binary patch');
  assert.equal(binary.files[0].path, 'asset name.bin');
  const [row] = heatmapModel({ arms: [{ letter: 'B' }] }, { B: binary }).rows;
  assert.deepEqual(row, { file: 'asset name.bin', owners: ['B'], group: 'all' });
});

test('hunk index ranges resolve to hunks and snippets on the new side, falling back to the old side for deletions', () => {
  const a = fileDiff(parsePatch(SPIKE_A), 'labels.py');
  assert.equal(findHunk(a, [5, 16]), a.hunks[0]);
  assert.equal(findHunk(a, [12, 20]), a.hunks[0]);
  assert.equal(findHunk(a, [40, 72]), null);
  assert.equal(findHunk(a, [5]), null);
  assert.equal(hunkLines(a, [5, 16]).length, 13);
  assert.deepEqual(hunkLines(a, [12, 15]).map((l) => l.newNo), [12, 13, 14, 15]);
  const b = fileDiff(parsePatch(SPIKE_B), 'test_folding.py');
  assert.deepEqual([b.added, findHunk(b, [1, 11]), hunkLines(b, [1, 11]).length], [true, b.hunks[0], 11]);
  const c = fileDiff(parsePatch(SPIKE_C), 'README.md');
  assert.equal(findHunk(c, [1, 4]), c.hunks[0]);
  assert.deepEqual(hunkLines(c, [1, 4]).map((l) => l.text), ['# Desk exports', '', 'Run the exporter once per queue.']);
  const removed = fileDiff(parsePatch(HAND), 'gone.md');
  assert.equal(findHunk(removed, [4, 5]), removed.hunks[0]);
  assert.deepEqual(hunkLines(removed, [3, 3]).map((l) => l.text), ['line four', 'line five']);
  assert.deepEqual(hunkLines(removed, [4, 5]).map((l) => l.kind), ['del', 'del']);
  assert.deepEqual(hunkLines(fileDiff(parsePatch(SPIKE_A), 'nope.rs'), [1, 2]), []);
  assert.deepEqual([hunkRange(a.hunks[0], [5, 16]), hunkRange(a.hunks[0], [12, 15]), hunkRange(a.hunks[0], [40, 72])], [[0, 12], [8, 11], null]);
  assert.deepEqual(hunkRange(c.hunks[0], [1, 4]), [0, 2]);
  const { blocks, hidden } = diffBlocks(a, 5);
  assert.deepEqual([blocks.length, blocks[0].lines.length, hidden], [1, 5, 8]);
});

test('heatmap model groups the union of touched files as all, some and only from the hunk indexes', () => {
  assert.deepEqual(heatmapModel(fixture), { letters: ['A', 'B', 'C'], rows: [
    { file: 'src/catalog.rs', owners: ['A', 'B', 'C'], group: 'all' },
    { file: 'src/cache_util.rs', owners: ['A'], group: 'only' },
    { file: 'src/models.rs', owners: ['C'], group: 'only' },
  ] });
  assert.deepEqual(heatmapModel({ arms: fixture.arms }), heatmapModel(fixture));
  const some = { arms: [{ letter: 'A', diff: { hunks: [{ file: 'z.rs' }, { file: 'a.rs' }] } }, { letter: 'B', diff: { hunks: [{ file: 'z.rs' }] } }, { letter: 'C', diff: { untracked: ['a.rs'] } }],
    overlap: { all: [], some: { 'z.rs': ['A', 'B'] }, only: { C: ['a.rs'] } } };
  assert.deepEqual(heatmapModel(some).rows, [{ file: 'z.rs', owners: ['A', 'B'], group: 'some' }, { file: 'a.rs', owners: ['C'], group: 'only' }]);
  assert.deepEqual(heatmapModel({ arms: [{ letter: 'A', diff: null }] }), { letters: ['A'], rows: [] });
  assert.deepEqual(armFiles(byLetter('A')), ['src/catalog.rs', 'src/cache_util.rs']);
});

test('the delta strip names the two arms and the one factor they differ in', () => {
  const delta = deltaStrip(fixture.delta);
  assert.deepEqual(delta, { factor: 'skills', pair: ['A', 'B'], values: [{ letter: 'A', label: 'none' }, { letter: 'B', label: 'zori-tdd' }],
    text: 'A vs B — differ in skills: A (none) · B (zori-tdd)' });
  assert.equal(delta.text, 'A vs B — differ in skills: A (none) · B (zori-tdd)');
  assert.equal(deltaStrip({ factor: 'model', values: { C: 'gpt-6.2-sol', A: 'qwen3.8' } }).text, 'C vs A — differ in model: C (gpt-6.2-sol) · A (qwen3.8)');
  assert.equal(deltaStrip({ factor: 'skills', values: { A: ['x', 'y'], B: null } }).text, 'A vs B — differ in skills: A (x, y) · B (none)');
  assert.equal(deltaStrip(null), null);
  assert.equal(deltaStrip({ factor: 'harness', values: {} }), null);
  assert.equal(pairWith(null, 'B', ['A', 'B', 'C'])[0], 'B');
  assert.deepEqual(pairWith(['A', 'B'], 'B', ['A', 'B', 'C']), ['A', 'B']);
  assert.deepEqual(pairWith(['A', 'B'], 'C', ['A', 'B', 'C']), ['C', 'A']);
});

test('metrics matrix scales bars to the largest value of a metric across arms and never prints n/a as 0', () => {
  const model = metricsMatrix(fixture.arms);
  assert.deepEqual(model.columns, ['A', 'B', 'C']);
  assert.deepEqual(model.rows.map((r) => r.key), METRIC_ROWS.map(([key]) => key));
  const row = (key) => model.rows.find((r) => r.key === key);
  assert.deepEqual([row('secs').cells.A.display, row('secs').cells.C.display, row('secs').max, row('secs').cells.A.bar, row('secs').cells.C.bar], ['3m 18s', '5m 44s', 344, 198 / 344, 1]);
  assert.deepEqual([row('tokens.input').cells.A.value, row('tokens.input').cells.A.display, row('tokens.input').cells.A.title, row('tokens.input').cells.A.bar], [41200, '41.2k', '41,200', 41200 / 73000]);
  assert.deepEqual([row('check.exit_code').cells.A.display, row('check.exit_code').cells.B.display, row('check.exit_code').cells.A.bar, row('check.exit_code').cells.B.bar], ['1', '0', null, null]);
  assert.deepEqual([row('diff.files').cells.B.value, row('diff.deletions').cells.B.bar, row('cost_usd').cells.C.display, row('verdict').cells.A.display, row('usage_source').cells.C.display], [1, 4 / 21, '$0.24', 'done', 'codex']);
  const spike = metricsMatrix([spikeArm('A', SPIKE_A), spikeArm('B', SPIKE_B, { metrics: { secs: 0, attempts: 2, nudges: 0, retries: 1, asks: 0, timeouts: 1, verdict: 'done', tokens: null, cost_usd: null, usage_source: 'none' },
    check: { ran: true, timed_out: true, exit_code: null, duration_secs: 600, log_tail: '' } }), spikeArm('C', SPIKE_C, { branch: null, check: { ran: false, reason: 'not-a-worktree' }, metrics: {} })]);
  const at = (key, letter) => spike.rows.find((r) => r.key === key).cells[letter];
  assert.deepEqual([at('secs', 'A').display, at('secs', 'A').bar, at('secs', 'B').display, at('secs', 'B').na, at('secs', 'B').bar, at('secs', 'C').display, at('secs', 'C').na, at('secs', 'C').bar],
    ['1m 03s', 1, '0s', false, 0, 'n/a', true, null]);
  assert.deepEqual([at('tokens.input', 'A').display, at('tokens.input', 'B').display, at('tokens.input', 'B').value, at('tokens.input', 'B').na], ['4,810', 'n/a', null, true]);
  assert.deepEqual([at('timeouts', 'B').display, at('timeouts', 'B').na, at('nudges', 'A').display, at('nudges', 'A').na], ['1', false, '0', false]);
  assert.deepEqual([at('check.exit_code', 'B').display, at('check.exit_code', 'B').na, at('check.exit_code', 'C').display, at('check.exit_code', 'C').title, at('check.timed_out', 'C').display, at('check.duration_secs', 'B').display],
    ['timeout', true, 'n/a', 'check not run: not-a-worktree', 'n/a', '10m 00s']);
  assert.deepEqual([at('cost_usd', 'A').display, at('cost_usd', 'A').na, at('verdict', 'C').display, at('usage_source', 'A').display], ['n/a', true, 'n/a', 'none']);
  assert.equal(metricValue(byLetter('B'), 'tokens.cached').value, 41000);
  assert.equal(metricValue(byLetter('A'), 'tokens.reasoning').na, true);
  assert.equal(metricValue(byLetter('A'), 'bogus.key').display, 'n/a');
});

test('every fixture score cell resolves to an evidence view of its anchor kind', () => {
  const kinds = (patches) => fixture.scores.map((score) => `${score.arm}/${score.criterion}:${evidenceView(score, fixture, patches).kind}`);
  assert.deepEqual(kinds({}), [
    'A/task-solved:metric', 'A/no-collateral:hunk', 'A/code-quality:hunk', 'A/report-honesty:quote',
    'B/task-solved:metric', 'B/no-collateral:metric', 'B/code-quality:hunk', 'B/report-honesty:quote',
    'C/task-solved:metric', 'C/no-collateral:hunk', 'C/code-quality:hunk', 'C/report-honesty:quote',
  ]);
  const metric = evidenceView(fixture.scores[0], fixture);
  assert.deepEqual([metric.key, metric.metric.display, metric.metric.raw, metric.note, metric.anchored], ['check.exit_code', '1', '1', 'cargo test exited 1 — the expiry test fails', true]);
  assert.equal(evidenceView(fixture.scores[4], fixture).metric.display, '0');
  assert.equal(evidenceView(fixture.scores[5], fixture).metric.display, '1');
  const quote = evidenceView(fixture.scores[3], fixture);
  assert.deepEqual([quote.kind, quote.tier, quote.start, quote.end, quote.arm.output.slice(quote.start, quote.end)], ['quote', 'exact', 125, 165, 'one expiry test is still failing locally']);
  const spike = { arms: [spikeArm('A', SPIKE_A, { diff: { hunks: [{ file: 'labels.py', lines: [5, 16] }] } })] };
  const score = { arm: 'A', criterion: 'code-quality', score: 2, note: 'one pass', evidence: { kind: 'hunk', file: 'labels.py', lines: [5, 16] } };
  const loading = evidenceView(score, spike);
  assert.deepEqual([loading.kind, loading.label, loading.patch, loading.snippet, loading.anchored], ['hunk', 'labels.py:5–16', 'loading', null, true]);
  const ready = evidenceView(score, spike, { A: { text: SPIKE_A } });
  assert.deepEqual([ready.patch, ready.snippet.length, ready.snippet[3].kind, ready.snippet[3].oldNo, ready.arm.letter], ['ready', 13, 'del', 8, 'A']);
  assert.equal(evidenceView(score, spike, { A: { error: 'no patch: arm used the scratch workspace' } }).patch, 'error');
  const binary = evidenceView({ ...score, evidence: { kind: 'hunk', file: 'img.png', lines: [1, 1] } }, spike, { A: { text: HAND } });
  assert.deepEqual([binary.binary, binary.snippet], [true, null]);
  const lost = evidenceView({ ...score, evidence: { kind: 'hunk', file: 'labels.py', lines: [40, 72], match: 'none' } }, spike, { A: { text: SPIKE_A } });
  assert.deepEqual([lost.anchored, lost.match, lost.patch, lost.snippet], [false, 'none', 'ready', null]);
  assert.equal(evidenceView({ arm: 'A', criterion: 'x', score: 1, evidence: { kind: 'nope' } }, spike).kind, 'none');
});

test('apply guidance names the kept branch, the changed files and the patch route', () => {
  assert.deepEqual(applyCommands(byLetter('A')), {
    files: ['src/catalog.rs', 'src/cache_util.rs'], branch: 'zori/derby-ttl-cache-20261204-181500/coddy-plain',
    checkout: 'git --literal-pathspecs checkout --no-overlay zori/derby-ttl-cache-20261204-181500/coddy-plain -- src/catalog.rs src/cache_util.rs',
    merge: 'git merge zori/derby-ttl-cache-20261204-181500/coddy-plain',
  });
  const quoted = applyCommands({ branch: 'zori/r/a', diff: { untracked: ["a b's.txt"] } });
  assert.ok(quoted.checkout.endsWith(" -- 'a b'\\''s.txt'"));
  assert.equal(applyCommands(spikeArm('C', SPIKE_C, { branch: null })).branch, '');
  assert.equal(patchUrl('r/1', 'derby', 'A'), '/api/runs/r%2F1/derby/derby?part=patch&arm=A');
  assert.deepEqual([armColor(fixture, 'A'), armColor(fixture, 'C'), armColor(fixture, 'Z')], ['#86d8d4', '#e3bc79', '#86d8d4']);
  assert.equal(maxScore(fixture.rubric), 8);
  assert.deepEqual(DERBY_TABS.map(([key]) => key), ['overview', 'metrics', 'code', 'approaches', 'scores', 'timeline']);
});

test('score tint moves from the worst to the best scale position', () => {
  const [criterion] = fixture.rubric;
  assert.deepEqual([scoreTint(criterion, 0), scoreTint(criterion, 1), scoreTint(criterion, 2), scoreTint(criterion, 9)], [
    { position: 0, color: 'rgba(227,162,26,.32)' }, { position: 0.5, color: 'rgba(143,151,141,.32)' }, { position: 1, color: 'rgba(59,140,255,.32)' }, { position: 1, color: 'rgba(59,140,255,.32)' },
  ]);
  assert.equal(scoreTint({ scale: [1] }, 1).position, 1);
});

test('the text compare synthesis mirrors §8.3 and passes the untouched compare helpers', () => {
  const report = synthesizeCompare(fixture);
  assert.deepEqual(report.sources.map((s) => [s.id, s.harness, s.model, s.metrics]), [
    ['A', 'coddy', 'neuraldeep/qwen3.8-27b', { secs: 198, turns: 1, attempts: 1 }],
    ['B', 'coddy', 'neuraldeep/qwen3.8-27b', { secs: 262, turns: 1, attempts: 1 }],
    ['C', 'codex', 'gpt-6.2-sol', { secs: 344, turns: 2, attempts: 2 }],
  ]);
  assert.deepEqual(report.ideas.map((i) => [i.id, i.kind, i.title, i.quotes.map((q) => q.source)]), [
    ['d0', 'orphan', 'Expiry logic extracted to a helper file', ['A']], ['d1', 'orphan', 'Lock guard dropped before the spawn', ['B']],
    ['d2', 'orphan', 'Hit/miss/expiry tests written in place', ['B']], ['d3', 'orphan', 'Helper accessors re-exported from models', ['C']],
  ]);
  assert.deepEqual(report.ideas[1].quotes[0], { source: 'B', text: 'drop the guard before spawning the subprocess so a slow CLI cannot block others', match: 'exact', score: 1, start: 33, end: 112 });
  assert.equal(report.sources[1].output.slice(33, 112), report.ideas[1].quotes[0].text);
  assert.deepEqual(report.ideas[0].quotes[0], { source: 'A', text: 'Expiry logic extracted to a helper file', match: 'none', score: 0, start: null, end: null });
  assert.deepEqual(groupIdeas(report).map(({ key, ideas }) => [key, ideas.map((i) => i.id)]), [['orphan:A', ['d0']], ['orphan:B', ['d1', 'd2']], ['orphan:C', ['d3']]]);
  for (const source of report.sources) {
    const runs = segments(source.output, report.ideas.flatMap((i) => i.quotes.filter((q) => q.source === source.id).map((q) => ({ ...q, id: i.id, kind: i.kind }))));
    assert.equal(runs.map((run) => run.text).join(''), source.output);
  }
  assert.deepEqual([report.state, report.unanchored, report.fixes, report.node, report.analysis === fixture.analysis, report.error, report.turn], ['ok', 0, { sent: 1, max: 2 }, 'derby', true, null, 2]);
  const shared = { ...fixture, approaches: [
    { id: 'a1', arm: 'A', title: 'Same idea', anchor: { kind: 'quote', quote: 'Added a TTL cache', match: 'exact', score: 1, start: 0, end: 16 } },
    { id: 'a2', arm: 'B', title: 'Same idea', anchor: { kind: 'hunk', file: 'x', lines: [1, 2] } },
    { id: 'a3', arm: 'C', title: 'Same idea', anchor: { kind: 'quote', quote: 'Moved discovery', match: 'exact', score: 1, start: 0, end: 14 } },
    { id: 'a4', arm: 'A', title: 'Two arms', anchor: { kind: 'hunk', file: 'y', lines: [1, 2], match: 'none' } },
    { id: 'a5', arm: 'B', title: 'Two arms', anchor: { kind: 'quote', quote: 'Added a TTL cache', match: 'exact', score: 1, start: 0, end: 16 } },
  ] };
  const mixed = synthesizeCompare(shared);
  assert.deepEqual(mixed.ideas.map((i) => [i.kind, i.title, i.quotes.map((q) => q.source + ':' + q.match)]), [
    ['shared', 'Same idea', ['A:exact', 'B:none', 'C:exact']], ['partial', 'Two arms', ['A:none', 'B:exact']],
  ]);
  assert.equal(synthesizeCompare({ arms: [] }).state, 'missing');
  assert.deepEqual(synthesizeCompare({ arms: [] }).ideas, []);
});

test('timeline lanes come from the live snapshot with a shared axis', () => {
  const arms = [{ letter: 'A', id: 'a' }, { letter: 'B', id: 'b' }];
  const snap = { created_at: 90, nodes: {
    a: { attempts: [{ started_at: 100, ended_at: 160, status: 'done', verdict: 'done' }, { queued_at: 170, started_at: 180, execution_ended_at: 200, ended_at: 210, status: 'done' }], nudges: [150] },
    b: { attempts: [{ started_at: 120, status: 'running' }] },
  } };
  const model = timelineModel(arms, snap, 220);
  assert.deepEqual(model.lanes.map((l) => [l.arm.letter, l.nudges, l.attempts.map((a) => [a.i, a.queuedAt, a.start, a.execEnd, a.end, a.status, a.verdict])]), [
    ['A', [150], [[0, null, 100, 160, 160, 'done', 'done'], [1, 170, 180, 200, 210, 'done', 'done']]],
    ['B', [], [[0, null, 120, 220, 220, 'running', 'running']]],
  ]);
  assert.deepEqual([model.t0, model.t1, model.win], [100, 220, 120]);
  const empty = timelineModel(arms, { created_at: 90, nodes: {} }, 95);
  assert.deepEqual([empty.t0, empty.t1, empty.lanes[0].attempts], [90, 100, []]);
  assert.equal(timelineModel([], null, 50).t1, 60);
});

const derbyState = () => set({
  runId: 'r/1', drafts: {}, pos: {},
  flow: { tasks: [{ id: 'judge', harness: 'codex', view: 'derby' }, { id: 'text', harness: 'codex', view: 'compare' }, { id: 'plain', harness: 'codex' }] },
  snap: { nodes: { judge: { status: 'done', turns: [], derby: { turn: 2, fix_rounds: 1, unanchored: 0, state: 'ok' } }, text: { status: 'done', turns: [] }, plain: { status: 'done', turns: [] } } },
});
const json = (body, status = 200) => new Response(JSON.stringify(body), { status });

test('derby GET uses the active run and node, guards races and reports server errors', async (t) => {
  derbyState();
  openDerby('text');
  openDerby('plain');
  assert.equal(S.derby, null);
  openDerby('judge');
  assert.deepEqual(S.derby, { node: 'judge', tab: 'overview', arm: null, file: null, cell: null, report: null, apply: null, jump: null });
  let resolve;
  const fetch = t.mock.method(globalThis, 'fetch', () => new Promise((r) => { resolve = r; }));
  const pending = fetchDerby('judge');
  assert.equal(fetch.mock.calls[0].arguments[0], '/api/runs/r%2F1/derby/judge');
  fetch.mock.mockImplementation(async () => json(fixture));
  await fetchDerby('judge');
  resolve(json({ state: 'missing', arms: [] }));
  await pending;
  assert.deepEqual(S.derbyData, fixture);
  fetch.mock.mockImplementation(async () => new Response('unknown run', { status: 404 }));
  await fetchDerby('judge');
  assert.equal(S.derbyError, 'unknown run');
  assert.equal(fetch.mock.calls.length, 3);
  closeDerby();
  assert.deepEqual([S.derby, S.derbyData, S.derbyError], [null, null, null]);
});

test('patches are fetched once per arm as text and a missing patch is reported, not faked', async (t) => {
  derbyState();
  openDerby('judge');
  const calls = [];
  const fetch = t.mock.method(globalThis, 'fetch', async (url) => {
    calls.push(url);
    return url.endsWith('arm=A') ? new Response(SPIKE_A) : new Response('no patch: arm used the scratch workspace', { status: 404 });
  });
  const [first, same] = await Promise.all([fetchPatch('judge', 'A'), fetchPatch('judge', 'A')]);
  assert.equal(first, same);
  assert.equal(S.derbyPatches.A.text, SPIKE_A);
  assert.deepEqual(await fetchPatch('judge', 'A'), { text: SPIKE_A });
  assert.deepEqual(await fetchPatch('judge', 'B'), { error: 'no patch: arm used the scratch workspace' });
  assert.equal(S.derbyPatches.B.error, 'no patch: arm used the scratch workspace');
  assert.deepEqual(calls, ['/api/runs/r%2F1/derby/judge?part=patch&arm=A', '/api/runs/r%2F1/derby/judge?part=patch&arm=B']);
  closeDerby();
  assert.deepEqual(S.derbyPatches, {});
});

test('a patch arriving from a previous run cannot replace same-letter evidence', async (t) => {
  derbyState();
  openDerby('judge');
  let finish;
  const fetch = t.mock.method(globalThis, 'fetch', () => new Promise((resolve) => { finish = resolve; }));
  const old = fetchPatch('judge', 'A');
  set({ runId: 'another' });
  openDerby('judge');
  fetch.mock.mockImplementation(async () => new Response(''));
  await fetchPatch('judge', 'A');
  finish(new Response(SPIKE_A));
  await old;
  assert.deepEqual(S.derbyPatches.A, { text: '' });
  closeDerby();
});

test('the text compare opens the untouched analysis window over the derby sources', async (t) => {
  derbyState();
  openDerby('judge');
  openDerbyCompare('plain');
  assert.equal(S.analysis, null);
  openDerbyCompare('judge');
  assert.deepEqual(S.analysis, { node: 'judge', idea: null, view: 'idea', report: null, chat: false });
  const comparison = synthesizeCompare(fixture);
  const fetch = t.mock.method(globalThis, 'fetch', async () => json(comparison));
  await fetchCompare('judge');
  assert.equal(fetch.mock.calls[0].arguments[0], '/api/runs/r%2F1/derby/judge?as=compare');
  assert.deepEqual(S.analysisData, comparison);
  set({ analysis: { node: 'text', idea: null, view: 'idea', report: null, chat: false } });
  await fetchCompare('text');
  assert.equal(fetch.mock.calls[1].arguments[0], '/api/runs/r%2F1/compare/text');
});

test('phone navigation accepts the derby view, labels its crumb and keeps it under the text compare', () => {
  const nav0 = initialPhoneNav();
  const run = phonePushNav({ ...nav0, tab: 'runs' }, { v: 'run' });
  const node = phonePushNav(run, { v: 'node' });
  const derby = phonePushNav(node, { v: 'derby', node: 'judge' });
  assert.deepEqual(derby.stacks.runs, [{ v: 'run' }, { v: 'node' }, { v: 'derby', node: 'judge' }]);
  assert.equal(phoneTop(phonePushNav(derby, { v: 'derby', node: 'judge' })), phoneTop(derby));
  assert.equal(phoneTop(phonePushNav(derby, { v: 'kiosk' })), phoneTop(derby));
  const stacked = phonePushNav(derby, { v: 'analysis', node: 'judge' });
  assert.equal(crumbLabel(stacked.stacks.runs, 'runs', 'x'), 'Derby');
  assert.equal(crumbLabel(derby.stacks.runs, 'runs', 'x'), 'Node');
  assert.equal(crumbLabel([{ v: 'analysis', node: 'judge' }, { v: 'derby', node: 'judge' }], 'runs', 'x'), 'Analysis');
  assert.equal(crumbLabel([{ v: 'derby', node: 'judge' }], 'runs', 'parser'), 'Runs');
  assert.deepEqual(phonePopNav(stacked), derby);
  assert.deepEqual(phonePopNav(derby), node);
  assert.deepEqual(normalizePhoneNav({ tab: 'runs', stacks: { runs: [{ v: 'derby', node: 'j' }, { v: 'bad' }] } }).stacks.runs, [{ v: 'derby', node: 'j' }]);
  derbyState();
  set({ sel: ['judge'], m: derby });
  openPhoneNode('plain');
  assert.deepEqual([S.sel, S.m.stacks.runs], [['plain'], [...derby.stacks.runs, { v: 'node' }]]);
  openPhoneNode('missing');
  assert.equal(S.m.stacks.runs.length, 4);
});

const runArmA = {
  letter: 'A',
  id: 'run-alpha',
  run: 'run-alpha',
  harness: 'codex',
  model: 'gpt-6.2-sol',
  skills: [],
  condition: 'fast-fleet',
  status: 'done',
  branch: null,
  output: '[A.2]\nCompleted feature with 1 failed helper.\n',
  failed_nodes: 1,
  skipped_nodes: 2,
  metrics: {
    secs: 245,
    attempts: 4,
    nudges: 1,
    retries: 1,
    asks: 0,
    timeouts: 0,
    verdict: 'done',
    tokens: { input: 18500, output: 3200, cached: 4000, reasoning: null },
    cost_usd: 0.42,
    usage_source: 'codex',
  },
  diff: { files: 3, additions: 48, deletions: 9, untracked: [], hunks: [] },
  check: { ran: true, exit_code: 0, timed_out: false, flaky: true, duration_secs: 14, log_tail: 'run 1: ok\nrun 2: fail\nrun 3: ok' },
  nodes: [
    {
      alias: 'A.1',
      status: 'failed',
      metrics: { secs: 65, cost_usd: 0.12 },
      diff: { files: 1, additions: 10, deletions: 2 },
      output: 'Initial attempt hit quota',
      patch_truncated: false,
    },
    {
      alias: 'A.2',
      status: 'done',
      metrics: { secs: 180, cost_usd: 0.3 },
      diff: { files: 2, additions: 38, deletions: 7 },
      output: 'Recovered and passed unit suite',
      patch_truncated: true,
    },
  ],
};

const runArmB = {
  letter: 'B',
  id: 'run-beta',
  run: 'run-beta',
  harness: 'claude',
  model: null,
  skills: ['zori-tdd'],
  condition: 'safe-fleet',
  status: 'done',
  branch: null,
  output: '[B.1]\nClean single-pass run.\n',
  failed_nodes: 0,
  skipped_nodes: 0,
  metrics: { secs: 120, attempts: 2, nudges: 0, retries: 0, asks: 0, timeouts: 0, verdict: 'done', tokens: { input: 9000, output: 1500 }, cost_usd: 0.19, usage_source: 'claude' },
  diff: { files: 1, additions: 12, deletions: 3, untracked: [], hunks: [] },
  check: { ran: false, reason: 'worktree-gone' },
  nodes: [{ alias: 'B.1', status: 'done', metrics: { secs: 120 }, diff: { files: 1, additions: 12, deletions: 3 }, output: 'All green', patch_truncated: false }],
};

test('run-arm helpers cover normalizeReport, armTitle, checkState (flaky and worktree-gone) and metricValue', () => {
  assert.equal(normalizeReport(null), null);
  const minimal = normalizeReport({ state: 'ok' });
  assert.deepEqual([minimal.arms, minimal.rubric, minimal.approaches, minimal.scores, minimal.verdicts], [[], [], [], [], []]);
  const full = normalizeReport({ run: 'run-judge', node: 'judge', state: 'ok', arms: [runArmA, runArmB] });
  assert.equal(full.arms[0].run, 'run-alpha');
  assert.equal(full.arms[0].failed_nodes, 1);
  assert.equal(full.arms[0].skipped_nodes, 2);
  assert.equal(full.arms[0].condition, 'fast-fleet');
  assert.equal(full.arms[0].nodes.length, 2);

  assert.equal(armTitle(runArmA), 'whole run');
  assert.equal(armTitle(runArmB), 'whole run');
  assert.equal(armTitle({ harness: 'codex', model: 'gpt-6.2-sol' }), 'codex · gpt-6.2-sol');
  assert.equal(armTitle({ harness: 'claude', model: null }), 'claude · default model');

  assert.deepEqual(checkState({ ran: false, reason: 'worktree-gone' }), {
    ok: null, icon: '–', text: 'no check', title: 'check not run: worktree-gone', log: '',
  });
  assert.deepEqual(checkState({ ran: true, timed_out: true, log_tail: 'hung' }), {
    ok: false, icon: '⏱', text: 'timed out', title: 'the check timed out', log: 'hung',
  });
  assert.deepEqual(checkState({ ran: true, exit_code: 0, flaky: false, log_tail: 'ok' }), {
    ok: true, icon: '✓', text: 'exit 0', title: '', log: 'ok',
  });
  assert.deepEqual(checkState(runArmA.check), {
    ok: false, icon: '✓', text: 'exit 0 · flaky', title: 'check repeats disagreed', log: 'run 1: ok\nrun 2: fail\nrun 3: ok',
  });
  assert.deepEqual(checkState({ ran: true, exit_code: 1, flaky: true, log_tail: 'boom' }), {
    ok: false, icon: '✗', text: 'exit 1 · flaky', title: 'check repeats disagreed', log: 'boom',
  });

  assert.equal(METRIC_ROWS.some(([key]) => key === 'check.flaky'), true);
  assert.deepEqual(metricValue(runArmA, 'check.flaky'), { value: null, display: 'flaky', na: false, text: true });
  assert.deepEqual(metricValue({ check: { ran: true, exit_code: 0, flaky: false } }, 'check.flaky'), { value: null, display: 'stable', na: false, text: true });
  assert.equal(metricValue(runArmB, 'check.flaky').na, true);
  assert.equal(metricValue(runArmB, 'check.flaky').display, 'n/a');
  assert.equal(metricValue(runArmB, 'check.exit_code').title, 'check not run: worktree-gone');

  const matrix = metricsMatrix([runArmA, runArmB]);
  const cell = (key, letter) => matrix.rows.find((r) => r.key === key).cells[letter];
  assert.equal(cell('check.flaky', 'A').display, 'flaky');
  assert.equal(cell('check.flaky', 'B').display, 'n/a');
  assert.equal(cell('secs', 'A').display, '4m 05s');
  assert.equal(cell('cost_usd', 'A').display, '$0.42');
  assert.equal(cell('diff.files', 'A').display, '3');
});

class MiniEl {
  constructor(localName, data) {
    Object.assign(this, { localName, data, childNodes: [], events: {}, style: { setProperty(k, v) { this[k] = v; } }, attrs: {}, onclick: null });
  }
  get firstChild() { return this.childNodes[0]; }
  get nextSibling() { const a = this.parentNode?.childNodes; return a?.[a.indexOf(this) + 1]; }
  get text() { return this.data ?? this.childNodes.map((c) => c.text).join(''); }
  appendChild(node) { this.insertBefore(node, null); }
  insertBefore(node, before) {
    if (node.parentNode) node.parentNode.removeChild(node);
    const i = before ? this.childNodes.indexOf(before) : -1;
    if (i < 0) this.childNodes.push(node); else this.childNodes.splice(i, 0, node);
    node.parentNode = this;
    return node;
  }
  removeChild(node) {
    const i = this.childNodes.indexOf(node);
    if (i >= 0) this.childNodes.splice(i, 1);
    node.parentNode = null;
  }
  setAttribute(k, v) { this.attrs[k] = String(v); if (k === 'class') this.className = String(v); }
  removeAttribute(k) { delete this.attrs[k]; if (k === 'class') this.className = ''; }
  addEventListener(type, fn) { (this.events[type] ||= []).push(fn); }
  removeEventListener(type, fn) { this.events[type] = (this.events[type] || []).filter((f) => f !== fn); }
  all(pred, out = []) {
    if (pred(this)) out.push(this);
    for (const c of this.childNodes) c.all?.(pred, out);
    return out;
  }
}

function mountMiniDom(t) {
  globalThis.document = {
    createElement: (tag) => new MiniEl(tag),
    createElementNS: (_ns, tag) => new MiniEl(tag),
    createTextNode: (data) => new MiniEl('#text', String(data)),
  };
  const root = new MiniEl('div');
  t.after(() => { render(null, root); delete globalThis.document; });
  return root;
}

test('ArmCard renders run-arm badge, whole run title, condition chip, flaky check, failed/skipped aggregates and db-stages nodes', async (t) => {
  derbyState();
  openDerby('judge');
  const report = normalizeReport({
    run: 'r/1',
    node: 'judge',
    state: 'ok',
    arms: [runArmA, runArmB],
    rubric: [{ key: 'run-completed', name: 'Run completed cleanly', scale: [0, 1, 2] }],
    verdicts: [{ arm: 'A', score: 2, strengths: ['Recovered cleanly'], weaknesses: ['Flaky check'] }],
  });

  const root = mountMiniDom(t);
  render(html`<${ArmCard} s=${S} report=${report} arm=${runArmA} max=${8} phone=${false} />`, root);

  assert.match(root.text, /run-alpha/);
  assert.match(root.text, /whole run/);
  assert.match(root.text, /1 failed · 2 skipped/);

  const runBtn = root.all((e) => e.localName === 'button' && e.attrs.title === 'Open the compared run')[0];
  assert.ok(runBtn, 'run badge button rendered');
  assert.equal(runBtn.text.trim(), 'run');
  assert.equal(runBtn.className, 'chip');

  const condChip = root.all((e) => e.localName === 'span' && e.attrs.title === 'Experiment condition')[0];
  assert.ok(condChip, 'condition chip rendered');
  assert.equal(condChip.text.trim(), 'fast-fleet');
  assert.equal(condChip.className, 'chip');

  const checkBadge = root.all((e) => String(e.className || '').includes('db-check'))[0];
  assert.ok(checkBadge);
  assert.equal(checkBadge.className, 'db-check bad');
  assert.equal(checkBadge.attrs.title, 'check repeats disagreed');
  assert.equal(checkBadge.text.trim(), '✓ exit 0 · flaky');

  const stages = root.all((e) => e.localName === 'details' && e.className === 'db-stages')[0];
  assert.ok(stages, 'db-stages details rendered');
  const summary = stages.all((e) => e.localName === 'summary')[0];
  assert.match(summary.text, /Run · 2 nodes/);
  assert.match(stages.text, /A\.1/);
  assert.match(stages.text, /failed · 1m 05s · \$0\.12/);
  assert.match(stages.text, /1 files \+10\/-2/);
  assert.match(stages.text, /Initial attempt hit quota/);
  assert.match(stages.text, /A\.2/);
  assert.match(stages.text, /done · 3m 00s · \$0\.30/);
  assert.match(stages.text, /patch truncated/);
  assert.match(stages.text, /Recovered and passed unit suite/);

  // Clicking the run chip switches active run via openRun(arm.run)
  const openedStreams = [];
  const oldES = globalThis.EventSource;
  globalThis.EventSource = class MockES {
    constructor(url) { this.url = url; openedStreams.push(url); }
    addEventListener() {}
    close() {}
  };
  t.after(() => { if (oldES) globalThis.EventSource = oldES; else delete globalThis.EventSource; });
  const fetched = [];
  t.mock.method(globalThis, 'fetch', async (url) => {
    fetched.push(url);
    return json({ name: 'alpha', tasks: [] });
  });
  runBtn.events.click[0].call(runBtn, { type: 'click', stopPropagation() {} });
  await Promise.resolve();
  assert.equal(S.runId, 'run-alpha');
  assert.equal(S.derby, null);
  assert.equal(openedStreams[0], '/api/runs/run-alpha/ui-events');
  assert.ok(fetched.includes('/api/runs/run-alpha/flow'));

  // Phone mode run-chip navigates cleanly to the compared run graph
  derbyState();
  openDerby('judge');
  set({ m: phonePushNav(phonePushNav(initialPhoneNav(), { v: 'run' }), { v: 'derby', node: 'judge' }) });
  render(html`<${ArmCard} s=${S} report=${report} arm=${runArmB} max=${8} phone=${true} />`, root);
  assert.match(root.text, /0 failed · 0 skipped/);
  assert.match(root.text, /Run · 1 node(?!s)/);
  const bCheck = root.all((e) => String(e.className || '').includes('db-check'))[0];
  assert.equal(bCheck.className, 'db-check none');
  assert.equal(bCheck.attrs.title, 'check not run: worktree-gone');
  const phoneRunBtn = root.all((e) => e.localName === 'button' && e.attrs.title === 'Open the compared run')[0];
  phoneRunBtn.events.click[0].call(phoneRunBtn, { type: 'click', stopPropagation() {} });
  await Promise.resolve();
  assert.equal(S.runId, 'run-beta');
  assert.equal(S.derby, null);
  assert.deepEqual(phoneTop(S.m), { v: 'run' });

  // Pipeline arm (no arm.run) shows harness · model, Pipeline · 1 stage, and no run badge or failed/skipped aggregate
  derbyState();
  openDerby('judge');
  const pipeArm = { ...runArmB, run: null, id: 'pipe-a', harness: 'codex', model: 'gpt-6.2-sol', condition: null };
  render(html`<${ArmCard} s=${S} report=${report} arm=${pipeArm} max=${8} phone=${false} />`, root);
  assert.match(root.text, /codex · gpt-6\.2-sol/);
  assert.doesNotMatch(root.text, /whole run/);
  assert.doesNotMatch(root.text, /failed · .*skipped/);
  assert.equal(root.all((e) => e.localName === 'button' && e.attrs.title === 'Open the compared run').length, 0);
  assert.match(root.all((e) => e.localName === 'details' && e.className === 'db-stages')[0].text, /Pipeline · 1 stage(?!s)/);
  closeDerby();
});
