// Run: node web/phone.test.mjs
// Pure phone-shell navigation and summary helpers; browser history wiring is not exercised here.
import {
  PHONE_TABS, initialPhoneNav, normalizePhoneNav, phonePushNav, phoneTabNav, phonePopNav, phoneTop,
  inboxSummary, orderedAttention, phoneHostStatus, chatTitle,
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
  const unordered = [{ kind: 'stale' }, { kind: 'proposal' }, { kind: 'failed' }, { kind: 'question' }];
  eq('phone inbox uses the mockup card order', orderedAttention(unordered).map((a) => a.kind), ['question', 'failed', 'proposal', 'stale']);
  eq('attention ordering is immutable', unordered.map((a) => a.kind), ['stale', 'proposal', 'failed', 'question']);
}

eq('live run host dot is green', phoneHostStatus({ runId: 'r', conn: 'live', harnesses: [] }), 'done');
eq('reconnecting run host dot is amber', phoneHostStatus({ runId: 'r', conn: 'reconnecting', harnesses: [] }), 'running');
eq('idle run host dot is neutral', phoneHostStatus({ runId: 'r', conn: 'idle', harnesses: [] }), 'pending');
eq('without a run, harnesses prove the server is healthy', phoneHostStatus({ runId: null, harnesses: [{ id: 'echo' }] }), 'done');
eq('without a run or harnesses, the host dot is red', phoneHostStatus({ runId: null, harnesses: [] }), 'failed');
eq('planner proposal title comes from the chat run', chatTitle({ chat: 'c2', runs: [{ run_id: 'c2', chat_title: 'add isolation' }] }), 'add isolation');
eq('planner proposal title falls back', chatTitle({ chat: 'missing', runs: [] }), 'planner chat');

if (failed) { console.error(`phone: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`phone: ${passed} cases passed`);
