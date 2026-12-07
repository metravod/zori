import { S, set, nodes, attention, openQuestionCount, activePlannerProposal, proposalStatus, applyProposal, steer } from './store.js';
import { nonBypassMode, MODE_BADGE } from './icons.js';
import { syncTimelineScroll } from './panels.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

const reset = () => set({
  runId: null, snap: null, flow: { name: 'x', tasks: [] }, pos: {}, drafts: {},
  settings: { default_cwd: '/tmp/A' }, chat: null, chatSnap: null, sel: [], right: null, toast: null,
});

reset();
set({
  snap: { nodes: {
    ask: { id: 'ask', status: 'waiting', optional: false, questions: [{ id: 1, text: 'continue?', answer: null, closed: false }] },
    answered: { id: 'answered', status: 'done', optional: false, questions: [{ id: 2, text: 'done?', answer: 'yes', closed: true }] },
    failed: { id: 'failed', status: 'failed', optional: false, questions: [] },
    optionalFailed: { id: 'optionalFailed', status: 'failed', optional: true, questions: [] },
    stale: { id: 'stale', status: 'stale', optional: false, questions: [] },
  } },
  chatSnap: { nodes: { chat: { proposal: { hash: 'h1', status: 'proposed', valid: true, spec: { tasks: [] } } } } },
});
eq('attention contains questions failures and stale nodes', attention().map((a) => a.kind), ['question', 'failed', 'failed', 'stale']);
ok('a planner proposal is not an attention item', !attention().some((a) => a.kind === 'proposal'));
eq('only open ASK questions count as questions', openQuestionCount(), 1);
eq('a proposed planner graph is the planner-specific active entity', activePlannerProposal()?.hash, 'h1');
set({ chatSnap: { nodes: { chat: { proposal: { hash: 'h1', status: 'proposed', valid: true, spec: { tasks: [] }, placed_at: 0 } } } } });
eq('a placed proposal clears the planner-specific active entity', activePlannerProposal(), null);
set({ chatSnap: { nodes: { chat: { proposal: { hash: 'h1', status: 'launched', valid: true, spec: { tasks: [] } } } } } });
eq('a launched proposal is not active', activePlannerProposal(), null);
set({ chatSnap: { nodes: { chat: { proposal: { hash: 'h1', status: 'rejected', valid: true, spec: { tasks: [] } } } } } });
eq('a rejected proposal is not active', activePlannerProposal(), null);
eq('a valid proposal is announced as ready', proposalStatus({ valid: true }), 'ready');
eq('an invalid proposal is announced as needing a fix', proposalStatus({ valid: false }), 'needs a fix');

reset();
set({ snap: { nodes: { failed: { id: 'failed', status: 'failed', optional: false, questions: [] } } } });
eq('failed runs stay visible as attention items', attention().map((a) => a.kind), ['failed']);
eq('failed runs do not count as open questions', openQuestionCount(), 0);

const lanes = { scrollTop: 144 }, names = { style: {} };
eq('timeline names initially synchronize to lane scroll', syncTimelineScroll(lanes, names), true);
eq('timeline names use the inverse vertical lane offset', names.style.transform, 'translateY(-144px)');
eq('timeline synchronization is stable at the same offset', syncTimelineScroll(lanes, names), false);
lanes.scrollTop = 0;
eq('timeline synchronization returns to the top', syncTimelineScroll(lanes, names), true);
eq('timeline top offset clears the inverse translation', names.style.transform, 'translateY(0px)');

reset();
const proposal = {
  hash: 'h1', status: 'proposed', valid: true,
  spec: { tasks: [{ id: 'a', harness: 'probe' }] },
};
set({ chat: 'chat-1', chatSnap: { nodes: { chat: { proposal } } } });
const originalFetch = globalThis.fetch, originalTimeout = globalThis.setTimeout;
let seenPath, seenBody;
globalThis.setTimeout = () => 0;
globalThis.fetch = async (path, opts) => {
  seenPath = path;
  seenBody = JSON.parse(opts.body);
  return new Response(JSON.stringify({ ok: true }));
};
try {
  applyProposal(proposal);
  eq('placing a proposal puts its tasks on the canvas', S.flow.tasks.map((t) => t.id), ['a']);
  eq('placing a proposal records its placed lifecycle locally', typeof S.chatSnap.nodes.chat.proposal.placed_at, 'number');
  eq('placing does not consume the proposal status', S.chatSnap.nodes.chat.proposal.status, 'proposed');
  eq('the placed proposal remains on the planner transcript node', !!S.chatSnap.nodes.chat.proposal, true);
  eq('the placed proposal no longer counts as active', activePlannerProposal(), null);
  eq('placing posts to the proposal lifecycle endpoint', seenPath, '/api/runs/chat-1/place-proposal');
  eq('placing sends the node and hash guard', seenBody, { node: 'chat', hash: 'h1' });
} finally {
  globalThis.fetch = originalFetch;
  globalThis.setTimeout = originalTimeout;
}

reset();
set({
  runId: 'run-1',
  snap: { nodes: {
    ask: { id: 'ask', status: 'waiting', questions: [{ id: 7, text: 'continue?', answer: null, closed: false }] },
    done: { id: 'done', status: 'done', session: {}, questions: [] },
  } },
});
{
  const originalFetch = globalThis.fetch;
  let seenPath, seenBody;
  globalThis.fetch = async (path, opts) => {
    seenPath = path;
    seenBody = JSON.parse(opts.body);
    return new Response(JSON.stringify({ ok: true }));
  };
  try {
    eq('steering a waiting node answers its open question', await steer('ask', 'go'), true);
    eq('the answer goes to the answer endpoint', seenPath, '/api/runs/run-1/answer');
    eq('the answer names the displayed node and question', seenBody, { node: 'ask', text: 'go', question_id: 7 });
    eq('steering a settled node uses the steer action', await steer('done', 'more'), true);
    eq('the steer goes to the steer endpoint', seenPath, '/api/runs/run-1/steer');
    eq('the steer names the displayed node', seenBody.node, 'done');
    globalThis.fetch = async () => new Response('nope', { status: 500 });
    eq('a rejected send reports failure so the draft survives', await steer('done', 'more'), false);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

reset();
set({
  flow: { name: 'modes', permission_mode: 'plan', tasks: [
    { id: 'inherited', harness: 'agy', in: 'a' },
    { id: 'override', harness: 'agy', in: 'b', permission_mode: 'bypass' },
  ] },
  drafts: { d1: { id: 'd1', harness: 'codex', in: 'c', permission_mode: 'accept-edits', x: 0, y: 0 } },
});
{
  const by = Object.fromEntries(nodes().map((n) => [n.id, n]));
  eq('task inherits flow permission_mode', by.inherited.permission_mode, 'plan');
  eq('task permission_mode overrides flow default', by.override.permission_mode, 'bypass');
  eq('draft carries its permission_mode', by.d1.permission_mode, 'accept-edits');
  eq('nonBypassMode hides unset and bypass', [nonBypassMode(null), nonBypassMode('bypass')], [null, null]);
  eq('nonBypassMode surfaces non-bypass modes with badge labels',
    ['accept-edits', 'plan', 'default'].map((m) => MODE_BADGE[nonBypassMode(m)]),
    ['accept-edits', 'plan', 'no-bypass']);
}

if (failed) { console.error(`store: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`store: ${passed} cases passed`);
