// Run: node web/graph.test.mjs
import { levels, layout, wouldCycle, uniqueId, serverTask, nearestOut, freeSpot, relationEdges, iterationChains, foldedGraph, W, H, STEP_X, STEP_Y } from './graph.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

const fan = [
  { id: 'a' }, { id: 'b' },
  { id: 'join', depends_on: ['a', 'b'] },
  { id: 'final', depends_on: ['join', 'a'] },
];
eq('levels are longest paths', Object.fromEntries(levels(fan)), { a: 0, b: 0, join: 1, final: 2 });
eq('cycles do not hang', Object.fromEntries(levels([{ id: 'x', depends_on: ['y'] }, { id: 'y', depends_on: ['x'] }])), { x: 1, y: 0 });
eq('unknown deps are ignored', Object.fromEntries(levels([{ id: 'x', depends_on: ['ghost'] }])), { x: 0 });

const pos = layout([...fan, { id: 'pinned', pos: { x: 5, y: 7 } }]);
eq('layout columns by level, rows by order', [pos.a, pos.b, pos.join, pos.final], [{ x: 0, y: 0 }, { x: 0, y: STEP_Y }, { x: STEP_X, y: 0 }, { x: 2 * STEP_X, y: 0 }]);
eq('saved positions win', pos.pinned, { x: 5, y: 7 });

const edges = [['a', 'join'], ['b', 'join'], ['join', 'final']];
ok('self edge is a cycle', wouldCycle(edges, 'a', 'a'));
ok('back edge is a cycle', wouldCycle(edges, 'final', 'a'));
ok('transitive back edge is a cycle', wouldCycle(edges, 'final', 'b'));
ok('forward edge is fine', !wouldCycle(edges, 'a', 'final'));
ok('sibling edge is fine', !wouldCycle(edges, 'a', 'b'));

eq('uniqueId slugs', uniqueId('Codex GPT/6', new Set()), 'codex-gpt-6');
eq('uniqueId counts up', uniqueId('x', new Set(['x', 'x-2'])), 'x-3');

eq('serverTask keeps unknown fields and drops canvas keys',
  serverTask({ id: 'n', harness: 'coddy', model: '', in: 'hi', depends_on: [], skills: ['s'], env: { A: '1' }, feeds: ['z'], born: 1, x: 10.4, y: 20.6 }),
  { id: 'n', harness: 'coddy', in: 'hi', skills: ['s'], env: { A: '1' }, pos: { x: 10, y: 21 } });
eq('serverTask preserves permission_mode when set and drops empty',
  serverTask({ id: 'n', harness: 'agy', in: 'hi', permission_mode: 'plan' }).permission_mode, 'plan');
eq('serverTask omits empty permission_mode',
  'permission_mode' in serverTask({ id: 'n', harness: 'agy', in: 'hi', permission_mode: '' }), false);

const cards = [{ id: 'a', x: 0, y: 0 }, { id: 'b', x: 0, y: 400 }];
eq('drop right of a card wires to it', nearestOut(cards, W + 80, H / 2 + 30)?.id, 'a');
eq('drop far away wires to nothing', nearestOut(cards, W + 900, 0), null);
eq('free spot skips an occupied slot', freeSpot(cards, 0, 0), STEP_Y);


eq('serverTask preserves orchestration provenance fields',
  serverTask({ id: 'reviewer', harness: 'echo', in: 'review', spawned_by: 'executor', reviews: 'executor', continues: null }),
  { id: 'reviewer', harness: 'echo', in: 'review', spawned_by: 'executor', reviews: 'executor' });
{
  const rel = [
    { id: 'executor' },
    { id: 'reviewer', depends_on: ['executor'], spawned_by: 'executor', reviews: 'executor' },
    { id: 'executor-v2', depends_on: ['reviewer'], continues: 'executor' },
    { id: 'helper', spawned_by: 'executor' },
  ];
  eq('relationEdges keeps continues and nonduplicate spawn provenance', relationEdges(rel), [
    { from: 'executor', to: 'executor-v2', kind: 'continues' },
    { from: 'executor', to: 'helper', kind: 'spawned_by' },
  ]);
  eq('relationEdges drops edges whose endpoints are absent', relationEdges([{ id: 'x', continues: 'ghost' }]), []);
}

// Iteration chains & canvas folding
{
  const twoStep = [
    { id: 'plan', x: 0, y: 0, status: 'done' },
    { id: 'impl', x: 300, y: 0, status: 'done', iteration: 1 },
    { id: 'review', x: 600, y: 0, status: 'done', iteration: 1, review_verdict: { verdict: 'changes_requested' } },
    { id: 'impl-v2', x: 900, y: 0, status: 'done', continues: 'impl', iteration: 2 },
    { id: 'review-v2', x: 1200, y: 0, status: 'running', continues: 'review', iteration: 2, review_verdict: { verdict: 'approved' } },
  ];
  const { chains, byNode } = iterationChains(twoStep);
  eq('iterationChains finds 2-step chains in chronological order', chains, [
    { rootId: 'impl', ids: ['impl', 'impl-v2'], latestId: 'impl-v2' },
    { rootId: 'review', ids: ['review', 'review-v2'], latestId: 'review-v2' },
  ]);
  eq('iterationChains byNode maps every chain member', byNode.get('impl-v2')?.rootId, 'impl');
  eq('iterationChains omits non-chain nodes from byNode', byNode.has('plan'), false);

  const es = [
    ['plan', 'impl'],
    ['impl', 'review'],
    ['review', 'impl-v2'],
    ['impl-v2', 'review-v2'],
    ['impl', 'impl-v2'],
  ];
  const rels = [
    { from: 'impl', to: 'impl-v2', kind: 'continues' },
    { from: 'review', to: 'review-v2', kind: 'continues' },
    { from: 'plan', to: 'impl', kind: 'spawned_by' },
    { from: 'plan', to: 'impl-v2', kind: 'spawned_by' },
  ];

  // Default folded: latest representative positioned at root (x, y)
  const folded = foldedGraph(twoStep, es, rels);
  eq('foldedGraph folds chains to single cards', folded.nodes.map((n) => n.id), ['plan', 'impl-v2', 'review-v2']);
  const fImpl = folded.nodes.find((n) => n.id === 'impl-v2');
  eq('folded representative keeps root coordinates', { x: fImpl.x, y: fImpl.y }, { x: 300, y: 0 });
  eq('folded representative carries chain metadata', fImpl.chain, {
    rootId: 'impl',
    ids: ['impl', 'impl-v2'],
    currentId: 'impl-v2',
    expanded: false,
    versions: [
      { id: 'impl', iteration: 1, status: 'done', verdict: null },
      { id: 'impl-v2', iteration: 2, status: 'done', verdict: null },
    ],
  });
  const fPlan = folded.nodes.find((n) => n.id === 'plan');
  ok('non-chain node passes through without chain metadata', fPlan === twoStep[0] && !('chain' in fPlan));

  // Edge remapping, deduplication, and self-loop removal
  eq('foldedGraph remaps, deduplicates, and drops self-loop edges', folded.edges, [
    ['plan', 'impl-v2'],
    ['impl-v2', 'review-v2'],
    ['review-v2', 'impl-v2'],
  ]);
  eq('foldedGraph hides internal continues and deduplicates external rels', folded.rels, [
    { from: 'plan', to: 'impl-v2', kind: 'spawned_by' },
  ]);

  // Picked version switches representative without moving card
  const picked = foldedGraph(twoStep, es, rels, { picked: { impl: 'impl', review: 'nonexistent' } });
  eq('picked switches representative and falls back on invalid id', picked.nodes.map((n) => n.id), ['plan', 'impl', 'review-v2']);
  const pImpl = picked.nodes.find((n) => n.id === 'impl');
  eq('picked representative stays at root coordinates', { x: pImpl.x, y: pImpl.y }, { x: 300, y: 0 });
  eq('picked chain currentId reflects selection', pImpl.chain.currentId, 'impl');
  eq('picked remaps edges to picked representative', picked.edges, [
    ['plan', 'impl'],
    ['impl', 'review-v2'],
    ['review-v2', 'impl'],
  ]);

  // Expanded chain restores all nodes, edges, and internal continues rels
  const exp = foldedGraph(twoStep, es, rels, { expanded: new Set(['impl']) });
  eq('expanded restores chain nodes while keeping other chains folded', exp.nodes.map((n) => n.id), ['plan', 'impl', 'review-v2', 'impl-v2']);
  eq('expanded nodes carry expanded chain metadata', exp.nodes.find((n) => n.id === 'impl').chain.expanded, true);
  eq('expanded nodes keep their own coordinates', exp.nodes.find((n) => n.id === 'impl-v2').x, 900);
  ok('expanded keeps internal continues relation visible',
    exp.rels.some((r) => r.kind === 'continues' && r.from === 'impl' && r.to === 'impl-v2'));
  ok('other folded chain still hides its internal continues relation',
    !exp.rels.some((r) => r.kind === 'continues' && r.from === 'review' && r.to === 'review-v2'));
}

// 3-step chain + disconnected/cyclic continues safety
{
  const threeStep = [
    { id: 'a', x: 10, y: 20, status: 'done' },
    { id: 'a-v2', x: 310, y: 20, status: 'failed', continues: 'a', iteration: 2 },
    { id: 'a-v3', x: 610, y: 20, status: 'done', continues: 'a-v2', iteration: 3 },
  ];
  const { chains } = iterationChains(threeStep);
  eq('iterationChains detects 3-step chain', chains, [{ rootId: 'a', ids: ['a', 'a-v2', 'a-v3'], latestId: 'a-v3' }]);
  const f3 = foldedGraph(threeStep, [['a', 'a-v2'], ['a-v2', 'a-v3']], relationEdges(threeStep));
  eq('3-step folded picks v3 at v1 coords', { id: f3.nodes[0].id, x: f3.nodes[0].x, y: f3.nodes[0].y }, { id: 'a-v3', x: 10, y: 20 });
  eq('3-step folded defaults root iteration to 1', f3.nodes[0].chain.versions.map((v) => v.iteration), [1, 2, 3]);
  eq('3-step folded removes internal edges and continues rels', { edges: f3.edges, rels: f3.rels }, { edges: [], rels: [] });

  const weird = [
    { id: 'orphan', continues: 'missing', status: 'done' },
    { id: 'self', continues: 'self', status: 'done' },
    { id: 'cyc1', continues: 'cyc2', status: 'done' },
    { id: 'cyc2', continues: 'cyc1', status: 'done' },
  ];
  eq('disconnected, self-loop, and cyclic continues produce no chains', iterationChains(weird).chains, []);
  eq('foldedGraph passes disconnected/cyclic nodes through safely', foldedGraph(weird, [['cyc1', 'cyc2']], []).nodes.map((n) => n.id), ['orphan', 'self', 'cyc1', 'cyc2']);
}

if (failed) { console.error(`graph: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`graph: ${passed} cases passed`);
