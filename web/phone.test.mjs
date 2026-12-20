// Run: node web/phone.test.mjs
// Pure phone-shell navigation and summary helpers; browser history wiring is not exercised here.
import {
  PHONE_TABS, initialPhoneNav, normalizePhoneNav, phonePushNav, phoneTabNav, phonePopNav, phoneTop,
  inboxSummary, orderedAttention, phoneHostStatus,
  flowRows, busGeometry, crumbLabel, runMeta, runStatus, keyboardCompressed,
} from './phone.js';
import { S } from './store.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

const nav0 = initialPhoneNav();
eq('initial nav starts at the inbox root', nav0, {
  tab: 'inbox', stacks: { inbox: [], runs: [], launch: [], planner: [], fleet: [] },
});
ok('every tab has its own stack array', new Set(PHONE_TABS.map((t) => nav0.stacks[t])).size === PHONE_TABS.length);
eq('the store initialises the contracted phone navigation state', S.m, nav0);

const runNav = phonePushNav({ ...nav0, tab: 'runs' }, { v: 'run' });
eq('push adds a run entry to the active tab only', runNav.stacks.runs, [{ v: 'run' }]);
eq('push is immutable', nav0.stacks.runs, []);
const nodeNav = phonePushNav(runNav, { v: 'node' });
eq('a card pushes node above run', nodeNav.stacks.runs, [{ v: 'run' }, { v: 'node' }]);
eq('top view is the pushed node', phoneTop(nodeNav), { v: 'node' });
eq('pushing the same view twice does not duplicate it', phonePushNav(nodeNav, { v: 'node' }).stacks.runs, [{ v: 'run' }, { v: 'node' }]);

const inboxNav = phonePushNav(nav0, { v: 'node' });
const switched = phoneTabNav(phoneTabNav(inboxNav, 'runs'), 'inbox');
eq('switching tabs preserves each stack', switched.stacks.inbox, [{ v: 'node' }]);
eq('switching tabs changes only the active tab', switched.tab, 'inbox');
eq('tapping the active tab pops to its root', phoneTabNav(switched, 'inbox').stacks.inbox, []);
const rootedElsewhere = phoneTabNav(nodeNav, 'launch', true);
eq('a root switch can clear the target stack', rootedElsewhere.stacks.launch, []);

eq('pop removes one entry by default', phonePopNav(nodeNav).stacks.runs, [{ v: 'run' }]);
eq('popstate depth trims to the recorded depth', phonePopNav(nodeNav, 'runs', 1).stacks.runs, [{ v: 'run' }]);
eq('missing history state means tab root', phonePopNav(nodeNav, 'runs', 0).stacks.runs, []);
eq('depth cannot resurrect entries', phonePopNav(phonePopNav(nodeNav), 'runs', 4).stacks.runs, [{ v: 'run' }]);
eq('popstate may select the tab encoded in history', phonePopNav(nodeNav, 'inbox', 0).tab, 'inbox');
{
  const fixed = normalizePhoneNav({ tab: 'bogus', stacks: { runs: [{ v: 'node' }, { v: 'bad' }] } });
  eq('invalid stored tab falls back to inbox', fixed.tab, 'inbox');
  eq('normalization drops unknown view types but keeps valid stacks', fixed.stacks.runs, [{ v: 'node' }]);
}

const summaryState = {
  runs: [
    { run_id: 'a', status: 'running' }, { run_id: 'b', status: 'running', chat_title: 'planner' },
    { run_id: 'c', status: 'completed' }, { run_id: 'd', status: 'running' },
  ],
  snap: { nodes: {
    live: { status: 'running' }, ask: { status: 'waiting' }, bad: { status: 'failed' },
    good: { status: 'done' }, stopped: { status: 'stopped' },
  } },
};
eq('inbox summary counts active runs and open-run nodes', inboxSummary(summaryState), { runs: 2, working: 1, failed: 1 });
eq('inbox summary tolerates empty state', inboxSummary({ runs: [], snap: null }), { runs: 0, working: 0, failed: 0 });
{
  const unordered = [{ kind: 'stale' }, { kind: 'failed' }, { kind: 'action' }, { kind: 'question' }];
  eq('phone inbox uses the mockup card order', orderedAttention(unordered).map((a) => a.kind), ['question', 'action', 'failed', 'stale']);
  eq('attention ordering is immutable', unordered.map((a) => a.kind), ['stale', 'failed', 'action', 'question']);
}

eq('live run host dot is green', phoneHostStatus({ runId: 'r', conn: 'live', harnesses: [] }), 'done');
eq('reconnecting run host dot is amber', phoneHostStatus({ runId: 'r', conn: 'reconnecting', harnesses: [] }), 'running');
eq('idle run host dot is neutral', phoneHostStatus({ runId: 'r', conn: 'idle', harnesses: [] }), 'pending');
eq('without a run, harnesses prove the server is healthy', phoneHostStatus({ runId: null, harnesses: [{ id: 'echo' }] }), 'done');
eq('without a run or harnesses, the host dot is red', phoneHostStatus({ runId: null, harnesses: [] }), 'failed');

// ── run screen helpers ─────────────────────────────────────────────────────
{
  const n = (id, deps = [], extra = {}) => ({ id, depends_on: deps, x: 0, y: 0, ...extra });
  // brief → reviewer/checks/audit → join (the Run mockup)
  const mock = [n('join', ['reviewer', 'checks', 'audit']), n('audit', ['brief'], { y: 320 }), n('brief'),
    n('reviewer', ['brief'], { y: 0 }), n('checks', ['brief'], { y: 160 })];
  const rows = flowRows(mock);
  eq('flow rows follow longest-path levels', rows.map((r) => r.map((x) => x.id)), [['brief'], ['reviewer', 'checks', 'audit'], ['join']]);
  eq('siblings keep canvas order (y)', rows[1].map((x) => x.id), ['reviewer', 'checks', 'audit']);
  eq('a skip edge puts the node at its longest path', flowRows([n('a'), n('b', ['a']), n('c', ['a', 'b'])]).map((r) => r.map((x) => x.id)), [['a'], ['b'], ['c']]);
  eq('independent nodes share the first row', flowRows([n('a'), n('b')]).map((r) => r.map((x) => x.id)), [['a', 'b']]);
  eq('empty graph has no rows', flowRows([]), []);
  eq('a dependency outside the graph does not leave an empty level', flowRows([n('a', ['gone'])]).map((r) => r.map((x) => x.id)), [['a']]);
  eq('a cycle still renders every node', flowRows([n('a', ['b']), n('b', ['a'])]).flat().map((x) => x.id).sort(), ['a', 'b']);

  const fan = busGeometry(rows[0], rows[1], mock);
  eq('fan-out bus: one stem from the single parent', fan.stems, [50]);
  eq('fan-out bus: drops into each sibling centre', fan.drops.map((x) => +x.toFixed(2)), [16.67, 50, 83.33]);
  eq('fan-out bus: bar spans the outer centres', fan.bar.map((x) => +x.toFixed(2)), [16.67, 83.33]);
  const join = busGeometry(rows[1], rows[2], mock);
  eq('join bus: stems from all three parents, one drop', [join.stems.length, join.drops], [3, [50]]);
  eq('no bus between unconnected rows', busGeometry([n('a')], [n('b')], [n('a'), n('b')]), null);
  eq('a leaf parent gets no stem', busGeometry([n('a'), n('leaf')], [n('b', ['a'])], [n('a'), n('leaf'), n('b', ['a'])]).stems, [25]);

}
eq('node crumb names the run below it', crumbLabel([{ v: 'run' }, { v: 'node' }], 'runs', 'parser-review'), 'parser-review');
eq('inbox node crumb names the tab', crumbLabel([{ v: 'node' }], 'inbox', 'x'), 'Inbox');
const analysisNav = phonePushNav(nodeNav, { v: 'analysis', node: 'review' });
const ideaNav = phonePushNav(analysisNav, { v: 'analysis', node: 'review', idea: 'i2' });
eq('idea pushes a detail on the node analysis', phoneTop(ideaNav), { v: 'analysis', node: 'review', idea: 'i2' });
eq('idea crumb names its analysis', crumbLabel(ideaNav.stacks.runs, 'runs', 'x'), 'Analysis');
eq('back from an idea restores analysis', phonePopNav(ideaNav), analysisNav);
eq('back from analysis restores node', phonePopNav(analysisNav), nodeNav);
// A derby view carries a node, so a second node's report must stack rather
// than be deduped away (review: "Open derby" on a second node was a no-op).
const derbyNav = phonePushNav(nodeNav, { v: 'derby', node: 'judge' });
const derbyOther = phonePushNav(derbyNav, { v: 'derby', node: 'other' });
eq('a second derby node stacks instead of deduping', phoneTop(derbyOther), { v: 'derby', node: 'other' });
eq('the second derby stacks on the first', derbyOther.stacks.runs,
  [...nodeNav.stacks.runs, { v: 'derby', node: 'judge' }, { v: 'derby', node: 'other' }]);
eq('re-opening the same derby node does not grow the stack', phoneTop(phonePushNav(derbyOther, { v: 'derby', node: 'other' })), { v: 'derby', node: 'other' });
eq('back from the second derby restores the first', phonePopNav(derbyOther), derbyNav);
eq('run crumb names the tab', crumbLabel([{ v: 'run' }], 'launch', 'x'), 'Launch');
{
  const t0 = 1_000_000;
  const st = { runId: 'r', pos: {}, drafts: {}, flow: { tasks: [{ id: 'a' }, { id: 'b' }, { id: 'c' }] },
    snap: { status: 'completed', created_at: t0, updated_at: t0 + 761, nodes: { a: { status: 'done' }, b: { status: 'done' }, c: { status: 'running' } } } };
  const m = runMeta(st);
  eq('run meta counts done of total and settled elapsed', [m.done, m.total, m.elapsed, m.live], [2, 3, 761, true]);
  eq('run status maps completed to done', runStatus(st), 'done');
  eq('a draft canvas has draft status', runStatus({ runId: null }), 'draft');
  eq('run meta without a snapshot is zero', runMeta({ runId: null, pos: {}, drafts: {}, flow: { tasks: [] }, snap: null }).elapsed, 0);
}

eq('keyboard compression opens only past the 120px viewport delta', [keyboardCompressed(844, 724), keyboardCompressed(844, 723), keyboardCompressed(844, 844)], [false, true, false]);
eq('keyboard compression ignores pinch-zoomed viewport shrinkage', [keyboardCompressed(844, 700, 1.2), keyboardCompressed(844, 700, 1.05), keyboardCompressed(844, 700, 1)], [false, true, true]);
ok('keyboard compression rejects non-finite measurements', !keyboardCompressed(NaN, 500) && !keyboardCompressed(800, undefined));

eq('before boot loads, the host dot is neutral', phoneHostStatus({ runId: null, harnesses: [], hostLoaded: false }), 'pending');

if (failed) { console.error(`phone: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`phone: ${passed} cases passed`);
