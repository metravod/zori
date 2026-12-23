// Run: node web/graph.test.mjs
import {
  levels, layout, wouldCycle, uniqueId, serverTask, nearestOut, freeSpot,
  relationEdges, iterationChains, foldedGraph, graphOrientation, portOut, portIn,
  edgePath, liveEdgePath, crewLinkPath, hitNode, computeFitView, compactModelName, sparkBars,
  W, H, STEP_X, STEP_Y,
} from './graph.js';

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

eq('card geometry matches 300x146 neon spec', { W, H, STEP_X, STEP_Y }, { W: 300, H: 146, STEP_X: 340, STEP_Y: 200 });

const pos = layout(fan);
eq('layout places levels top-down with parallel branches side-by-side',
  [pos.a, pos.b, pos.join, pos.final],
  [{ x: 0, y: 0 }, { x: STEP_X, y: 0 }, { x: STEP_X / 2, y: STEP_Y }, { x: STEP_X / 2, y: 2 * STEP_Y }]);

const withPinned = layout([...fan, { id: 'pinned', pos: { x: 920, y: 510 } }]);
eq('saved positions win verbatim', withPinned.pinned, { x: 920, y: 510 });
eq('non-colliding saved pos leaves auto-layout symmetric',
  [withPinned.a, withPinned.b, withPinned.join, withPinned.final],
  [{ x: 0, y: 0 }, { x: STEP_X, y: 0 }, { x: STEP_X / 2, y: STEP_Y }, { x: STEP_X / 2, y: 2 * STEP_Y }]);

const collidingPinned = layout([{ id: 'pinned', pos: { x: 5, y: 7 } }, { id: 'fresh' }]);
eq('colliding saved pos is preserved and unpositioned card avoids overlap', collidingPinned.pinned, { x: 5, y: 7 });
ok('unpositioned card shifts clear of pinned card', Math.abs(collidingPinned.fresh.x - 5) >= W + 20);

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
eq('drop below a card wires to it in vertical mode', nearestOut(cards, W / 2, H + 50, 'vertical')?.id, 'a');
eq('drop right of a card wires to it in horizontal/auto mode', nearestOut(cards, W + 80, H / 2 + 30)?.id, 'a');
eq('drop far away wires to nothing', nearestOut(cards, W + 900, 0), null);
eq('free spot skips an occupied slot', freeSpot(cards, 0, 0), STEP_Y);
eq('hitNode catches card interior and port margin', hitNode(cards, W / 2, -12, 'b')?.id, 'a');
eq('hitNode excludes source node', hitNode(cards, W / 2, H / 2, 'a'), undefined);

// Orientation detection, ports, edge paths, fitView, model naming, sparkBars
{
  const diamondTasks = [
    { id: 'A' },
    { id: 'B', depends_on: ['A'] },
    { id: 'C', depends_on: ['A'] },
    { id: 'D', depends_on: ['B', 'C'] },
  ];
  const dp = layout(diamondTasks);
  eq('diamond top-down layout puts B and C side-by-side between A and D',
    [dp.A, dp.B, dp.C, dp.D],
    [{ x: STEP_X / 2, y: 0 }, { x: 0, y: STEP_Y }, { x: STEP_X, y: STEP_Y }, { x: STEP_X / 2, y: 2 * STEP_Y }]);
  const dNodes = diamondTasks.map((t) => ({ ...t, ...dp[t.id] }));
  const dEdges = [['A', 'B'], ['A', 'C'], ['B', 'D'], ['C', 'D']];
  eq('diamond graph detects vertical orientation', graphOrientation(dNodes, dEdges), 'vertical');
  eq('vertical ports sit at bottom-center and top-center',
    [portOut(dNodes[0], 'vertical'), portIn(dNodes[1], 'vertical')],
    [[dp.A.x + W / 2, dp.A.y + H], [dp.B.x + W / 2, dp.B.y]]);

  const legacyH = [
    { id: 'a', x: 0, y: 0 },
    { id: 'b', x: 300, y: 0 },
    { id: 'c', x: 600, y: 0 },
  ];
  eq('legacy left-to-right saved positions detect horizontal orientation',
    graphOrientation(legacyH, [['a', 'b'], ['b', 'c']]), 'horizontal');
  eq('horizontal ports sit at right-center and left-center',
    [portOut(legacyH[0], 'horizontal'), portIn(legacyH[1], 'horizontal')],
    [[W, H / 2], [300, H / 2]]);

  const skipPath = edgePath(dNodes[0], dNodes[3], 'vertical', [
    dNodes[0],
    { id: 'mid', x: dp.A.x, y: STEP_Y },
    dNodes[3],
  ]);
  ok('skip-level vertical edge routes around blocking middle node via gutter', skipPath.includes('V'));
  ok('liveEdgePath builds cubic curve in both orientations',
    liveEdgePath([150, 146], [150, 200], 'vertical').startsWith('M150,146 C')
    && liveEdgePath([300, 73], [340, 73], 'horizontal').startsWith('M300,73 C'));

  const fit = computeFitView(dNodes, { width: 720, height: 820 });
  ok('computeFitView fits diamond graph cleanly inside stage below toolbar',
    fit.k >= 0.35 && fit.k <= 1.08 && dp.A.y * fit.k + fit.y >= 90);

  eq('compactModelName keeps variant and strips provider prefix',
    compactModelName('anthropic/claude-sonnet-4-5-20250929'), 'claude-sonnet-4-5-20250929');
  eq('compactModelName strips nested provider prefix',
    compactModelName('openrouter/deepseek/deepseek-r1-0528'), 'deepseek-r1-0528');
  eq('compactModelName falls back cleanly', compactModelName(''), 'default model');

  eq('sparkBars returns quiet empty state on missing or zero samples',
    { hasData: sparkBars([]).hasData, len: sparkBars([]).bars.length, sum: sparkBars([0, 0]).bars.reduce((a, b) => a + b, 0) },
    { hasData: false, len: 44, sum: 0 });
  const sp = sparkBars([2, 4, 8], 44);
  eq('sparkBars right-aligns up to 44 normalized real samples',
    { hasData: sp.hasData, len: sp.bars.length, tail: sp.bars.slice(-3) },
    { hasData: true, len: 44, tail: [0.25, 0.5, 1] });
  eq('sparkBars keeps only the newest 44 samples', sparkBars(Array.from({ length: 60 }, (_, i) => i + 1), 44).bars.length, 44);
}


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

// Crew message link curve geometry
{
  const left = { id: 'a', x: 0, y: 0 };
  const right = { id: 'b', x: STEP_X, y: 0 };
  const below = { id: 'c', x: 0, y: STEP_Y };
  eq('crewLinkPath skips self and missing endpoints', [crewLinkPath(left, left), crewLinkPath(left, null)], [null, null]);
  const ab = crewLinkPath(left, right, false);
  ok('crewLinkPath produces quadratic curve from A right edge to B left edge', /^M300,73 Q[\d.-]+,[\d.-]+ 335,73$/.test(ab), ab);
  const abOpp = crewLinkPath(left, right, true);
  const baOpp = crewLinkPath(right, left, true);
  const parseQ = (d) => d.match(/^M([\d.-]+),([\d.-]+) Q([\d.-]+),([\d.-]+) ([\d.-]+),([\d.-]+)$/)?.slice(1).map(Number);
  const pAB = parseQ(abOpp), pBA = parseQ(baOpp);
  ok('opposite horizontal crew links separate cleanly on y-axis', pAB && pBA && pAB[1] > 73 && pBA[1] < 73 && pAB[3] > pAB[1] && pBA[3] < pBA[1], `${abOpp} vs ${baOpp}`);
  const acOpp = crewLinkPath(left, below, true);
  const caOpp = crewLinkPath(below, left, true);
  const pAC = parseQ(acOpp), pCA = parseQ(caOpp);
  ok('opposite vertical crew links separate cleanly on x-axis', pAC && pCA && pAC[0] < 150 && pCA[0] > 150 && pAC[2] < pAC[0] && pCA[2] > pCA[0], `${acOpp} vs ${caOpp}`);
}

if (failed) { console.error(`graph: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`graph: ${passed} cases passed`);
