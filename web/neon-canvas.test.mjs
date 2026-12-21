import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  W, H, STEP_X, STEP_Y, layout, graphOrientation, portOut, portIn,
  edgePath, nearestOut, freeSpot, hitNode, computeFitView, adjustViewForResize, compactModelName,
  sparkBars, wouldCycle, relationEdges, foldedGraph,
} from './graph.js';
import {
  S, set, nodes, edges, select, focusNode, setCenterView, setFocusCanvas,
  moveNodes, settleMove, connect, applySnapshot,
} from './store.js';
import { activityOf } from './canvas.js';
import { resolveNodeTab } from './desktop.js';

test('A1 • Graph / List / Timeline switch keeps active run and selection without spawning a run', () => {
  set({
    runId: 'run-a1',
    snap: { status: 'running', nodes: { a: { id: 'a', status: 'done' }, b: { id: 'b', status: 'running' } } },
    flow: { name: 'a1-flow', tasks: [{ id: 'a', harness: 'coddy' }, { id: 'b', harness: 'devin', depends_on: ['a'] }] },
    pos: layout([{ id: 'a' }, { id: 'b', depends_on: ['a'] }]),
    drafts: {}, sel: [], selEdge: null, right: null, centerView: 'graph', focusCanvas: false,
  });
  focusNode('b');
  assert.deepEqual(S.sel, ['b']);
  assert.equal(S.right, 'node');
  assert.equal(S.nodeTabRequest.tab, 'Transcript');

  setCenterView('list');
  assert.equal(S.runId, 'run-a1');
  assert.deepEqual(S.sel, ['b']);

  setCenterView('timeline');
  assert.equal(S.runId, 'run-a1');
  assert.deepEqual(S.sel, ['b']);

  setCenterView('graph');
  setFocusCanvas(true);
  assert.equal(S.focusCanvas, true);
  assert.deepEqual(S.sel, ['b']);
  setFocusCanvas(false);
  assert.equal(S.focusCanvas, false);
});

test('A2 • diamond A -> B, C -> D layout, 4 edges, live activity, question priority, and honest empty spark', () => {
  const tasks = [
    { id: 'A', harness: 'coddy', model: 'anthropic/claude-sonnet-4-5' },
    { id: 'B', harness: 'devin', model: 'openai/gpt-5.3-codex', depends_on: ['A'] },
    { id: 'C', harness: 'agy', model: 'google/gemini-2.5-pro', depends_on: ['A'] },
    { id: 'D', harness: 'codex', model: 'openai/gpt-5.3-codex', depends_on: ['B', 'C'] },
  ];
  const pos = layout(tasks);
  assert.equal(pos.B.y, STEP_Y);
  assert.equal(pos.C.y, STEP_Y);
  assert.notEqual(pos.B.x, pos.C.x);
  assert.equal(pos.A.y, 0);
  assert.equal(pos.D.y, 2 * STEP_Y);

  const ns = tasks.map((t) => ({ ...t, depends_on: t.depends_on || [], ...pos[t.id] }));
  const es = edges(ns);
  assert.equal(es.length, 4);
  assert.equal(graphOrientation(ns, es), 'vertical');

  // Activity priority: open question > failed/running > waiting deps > done summary
  assert.equal(
    activityOf({ status: 'running', progress: { activity: 'Editing canvas.js' }, questions: [{ id: 'q1', text: 'Ship v2?' }] }),
    'asks: Ship v2?',
  );
  assert.equal(
    activityOf({ status: 'failed', stderr_preview: 'TypeError: boom\n  at line 1', questions: [{ id: 'q2', text: 'Retry?', answer: 'yes' }] }),
    'TypeError: boom',
  );
  assert.equal(
    activityOf({ status: 'running', progress: { activity: 'Running cargo test' } }),
    'Running cargo test',
  );
  assert.equal(
    activityOf({ status: 'pending', depends_on: ['B', 'C'] }),
    'waits for B, C',
  );
  assert.equal(
    activityOf({ status: 'done', output_preview: '# Summary\nAll green' }),
    '# Summary',
  );
  assert.equal(
    activityOf({ status: 'done', review_verdict: { verdict: 'approved', target: 'impl' } }),
    'Approved · impl',
  );

  // Empty spark history stays quiet with zero fabricated bars
  const emptySpark = sparkBars([]);
  assert.equal(emptySpark.hasData, false);
  assert.equal(emptySpark.bars.length, 44);
  assert.ok(emptySpark.bars.every((b) => b === 0));

  // Real samples populate up to 44 bars without synthetic noise
  const realSpark = sparkBars([0, 3, 6, 12]);
  assert.equal(realSpark.hasData, true);
  assert.equal(realSpark.bars.length, 44);
  assert.deepEqual(realSpark.bars.slice(-4), [0, 0.25, 0.5, 1]);
});

test('A3 • all node statuses, selection halo separation, Retry availability, and reduced-motion rules', () => {
  const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
  const canvasSrc = readFileSync(new URL('./canvas.js', import.meta.url), 'utf8');

  const statuses = ['done', 'running', 'failed', 'pending', 'draft', 'stale', 'skipped', 'queued', 'supervising', 'waiting', 'stopped'];
  for (const st of statuses) {
    assert.ok(css.includes(`.stage .canvas .st-${st}`), `canvas neon status token for ${st}`);
  }
  assert.ok(css.includes('width: 300px; height: 146px;'), '300x146 card CSS geometry');
  assert.ok(css.includes('border-radius: 15px;'), '15px card border radius');
  assert.ok(css.includes('background-color: #0d0e16;'), 'graphite #0D0E16 canvas');
  assert.ok(css.includes('--green: #45f6aa; --amber: #ffbf4d; --red: #ff607d; --purple: #b592ff;'), 'neon palette tokens');
  assert.ok(css.includes('.canvas .card.sel,\n.canvas .card.sel:hover {\n  background: linear-gradient(153deg, #302647, #1b1932 64%, #211d39);\n  border-color: var(--c);'), 'inner border preserves status color under #b592ff selection halo');
  assert.ok(css.includes('0 0 0 2.5px #b592ff'), 'outer selection halo uses #B592FF');
  assert.ok(css.includes('.canvas .card.st-pending:not(.sel)'), 'pending keeps dashed grey style');
  assert.ok(canvasSrc.includes('card-retry') && canvasSrc.includes('rerun(n.id)'), 'failed node renders real Retry action');

  const reducedBlock = css.slice(css.indexOf('@media (prefers-reduced-motion: reduce)'));
  assert.ok(reducedBlock.includes('animation: none !important'), 'reduced motion disables animations');
  assert.ok(reducedBlock.includes('.dot.st-running') && reducedBlock.includes('.canvas .edge'), 'reduced motion stops running dots and edge animations');
});

test('A4 • manual drag preserves positions across snapshots, Shift multi-select, cycles, Fit, and relation types', async () => {
  const tasks = [
    { id: 'plan', harness: 'coddy' },
    { id: 'impl', harness: 'devin', depends_on: ['plan'], iteration: 1 },
    { id: 'review', harness: 'agy', depends_on: ['impl'], reviews: 'impl', spawned_by: 'plan' },
    { id: 'impl-v2', harness: 'devin', depends_on: ['review'], continues: 'impl', iteration: 2 },
  ];
  const initialPos = layout(tasks);
  set({
    runId: 'run-a4',
    flow: { name: 'a4', tasks },
    snap: { rev: 1, status: 'running', nodes: Object.fromEntries(tasks.map((t) => [t.id, { id: t.id, status: 'done', depends_on: t.depends_on || [] }])) },
    pos: { ...initialPos },
    drafts: {}, sel: [], selEdge: null, right: null, nodeTabRequest: null, logs: [], spark: {},
  });

  // Shift multi-select does not open inspector or request a tab
  select('plan', false);
  select('impl', true);
  assert.deepEqual(S.sel, ['plan', 'impl']);
  assert.equal(S.right, null);
  assert.equal(S.nodeTabRequest, null);

  // Drag group and settle onto 10px grid
  const beforePlan = { ...S.pos.plan };
  const beforeImpl = { ...S.pos.impl };
  moveNodes(['plan', 'impl'], 43, 67, true);
  settleMove(['plan', 'impl']);
  assert.deepEqual(S.pos.plan, { x: Math.round((beforePlan.x + 43) / 10) * 10, y: Math.round((beforePlan.y + 67) / 10) * 10 });
  assert.deepEqual(S.pos.impl, { x: Math.round((beforeImpl.x + 43) / 10) * 10, y: Math.round((beforeImpl.y + 67) / 10) * 10 });
  assert.equal(S.right, null);

  // Subsequent live SSE snapshot must NOT overwrite manual positions
  const movedPlan = { ...S.pos.plan };
  await applySnapshot('run-a4', {
    rev: 2,
    status: 'running',
    nodes: {
      plan: { id: 'plan', status: 'done', depends_on: [] },
      impl: { id: 'impl', status: 'running', depends_on: ['plan'], progress: { activity_events: 4 } },
      review: { id: 'review', status: 'pending', depends_on: ['impl'] },
      'impl-v2': { id: 'impl-v2', status: 'pending', depends_on: ['review'] },
    },
  });
  assert.deepEqual(S.pos.plan, movedPlan);
  assert.deepEqual(S.spark.impl, [4]);

  // Cycle check blocks closing a cycle
  const ns = nodes(S);
  const es = edges(ns);
  assert.equal(wouldCycle(es, 'review', 'plan'), true);
  assert.equal(wouldCycle(es, 'plan', 'plan'), true);

  // Relation edges preserve continues + spawned_by and fold cleanly
  const rels = relationEdges(ns);
  assert.ok(rels.some((r) => r.kind === 'continues' && r.from === 'impl' && r.to === 'impl-v2'));
  assert.ok(rels.some((r) => r.kind === 'spawned_by' && r.from === 'plan' && r.to === 'review'));
  const folded = foldedGraph(ns, es, rels);
  assert.equal(folded.nodes.some((n) => n.id === 'impl-v2' && n.chain?.versions?.length === 2), true);

  // Fit view returns valid scale & offsets
  const fit = computeFitView(folded.nodes, { width: 800, height: 760 });
  assert.ok(fit && fit.k >= 0.35 && fit.k <= 1.08);

  // Canvas resize when inspector opens re-fits auto-fitted canvases so right cards stay unoccluded,
  // while manually panned/zoomed canvases keep their zoom and shift their visual center.
  const wideRect = { width: 1120, height: 820 };
  const narrowRect = { width: 680, height: 820 };
  const wideFit = computeFitView(folded.nodes, wideRect);
  const autoAdjusted = adjustViewForResize(wideFit, folded.nodes, wideRect, narrowRect, true);
  assert.deepEqual(autoAdjusted, computeFitView(folded.nodes, narrowRect));
  for (const n of folded.nodes) {
    const rightEdge = autoAdjusted.x + (n.x + W) * autoAdjusted.k;
    assert.ok(rightEdge <= narrowRect.width, `card ${n.id} right edge ${rightEdge} fits inside ${narrowRect.width}`);
  }
  const manualView = { x: 140, y: 120, k: 1.25 };
  const manualAdjusted = adjustViewForResize(manualView, folded.nodes, wideRect, narrowRect, false);
  assert.equal(manualAdjusted.k, 1.25);
  assert.equal(manualAdjusted.x, 140 + (narrowRect.width - wideRect.width) / 2);
  assert.equal(manualAdjusted.y, 120);
});

test('A5 • long ID/model formatting, inspector Chat vs Settings transitions, and draft default Settings', () => {
  assert.equal(
    compactModelName('anthropic/claude-3-7-sonnet-20250219-thinking'),
    'claude-3-7-sonnet-20250219-thinking',
  );
  assert.equal(compactModelName('openai/gpt-5.3-codex-mini'), 'gpt-5.3-codex-mini');

  const longId = 'security-architecture-review-very-long-node-identifier';
  set({
    runId: 'run-a5',
    snap: { nodes: { [longId]: { id: longId, status: 'done' } } },
    flow: { name: 'a5', tasks: [{ id: longId, harness: 'claude', model: 'anthropic/claude-sonnet-4-5', husky: 'reviewer', optional: true }] },
    drafts: {}, sel: [], right: null, nodeTabRequest: null,
  });

  // Card click -> Chat ('Transcript')
  focusNode(longId);
  assert.equal(S.right, 'node');
  assert.equal(resolveNodeTab({ phone: false, runId: 'run-a5', node: { id: longId, draft: false }, request: S.nodeTabRequest }), 'Transcript');

  // Mode click on SAME node -> Settings ('Brief')
  focusNode(longId, 'Brief');
  assert.equal(resolveNodeTab({ phone: false, runId: 'run-a5', node: { id: longId, draft: false }, request: S.nodeTabRequest }), 'Brief');

  // Card click again on SAME node -> back to Chat ('Transcript')
  focusNode(longId);
  assert.equal(resolveNodeTab({ phone: false, runId: 'run-a5', node: { id: longId, draft: false }, request: S.nodeTabRequest }), 'Transcript');

  // Draft node defaults to Settings ('Brief') even when clicked normally
  assert.equal(resolveNodeTab({ phone: false, runId: null, node: { id: 'new-draft', draft: true }, request: { runId: null, id: 'new-draft', tab: 'Transcript' } }), 'Brief');
});

test('neon canvas • no demo/sample/fake generator artifacts in canvas, graph, app, or styles', () => {
  for (const file of ['./graph.js', './canvas.js', './app.js', './styles.css']) {
    const src = readFileSync(new URL(file, import.meta.url), 'utf8');
    assert.ok(!/globalThis\.demo|viewer\.js|whales2human|\bsimulate\s*\(|\bsample\s*\(/.test(src), `no fake demo code in ${file}`);
  }
});
