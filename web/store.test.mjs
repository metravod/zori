import { S, set, nodes, attention, urgent, isBatchAction, batchActionView, openQuestionCount, activePlannerProposal, proposalStatus, applyProposal, steer, approveAction, rejectAction, applySnapshot, setOrchestration, hasPlannerNode, openRun, select, plannerNode, toggle, openChat, updatePendingNode, retryOn, runNode, retryNodeDetail } from './store.js';
import { nonBypassMode, MODE_BADGE } from './icons.js';
import { syncTimelineScroll, canSteerNode } from './panels.js';
import { STEP_Y } from './graph.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

const reset = () => set({
  runId: null, snap: null, flow: { name: 'x', tasks: [] }, pos: {}, drafts: {},
  settings: { default_cwd: '/tmp/A' }, chat: null, chatSnap: null, sel: [], right: null, toast: null, details: {},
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
  flow: { name: 'steer', tasks: [
    { id: 'ask', harness: 'echo', in: 'x' },
    { id: 'done', harness: 'echo', in: 'x' },
  ] },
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
    const projected = Object.fromEntries(nodes().map((n) => [n.id, n]));
    eq('the compact session alone enables steering before lazy node details load', canSteerNode(projected.done, null), true);
    eq('a stale session handle is not steerable without a live-session guarantee', canSteerNode({ status: 'stale', session: {} }, null), false);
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


reset();
set({
  runId: 'run-orch',
  flow: { name: 'orch', tasks: [
    { id: 'executor', harness: 'echo', in: 'implement' },
    { id: 'deploy', harness: 'echo', in: 'deploy', depends_on: ['executor'] },
  ] },
  snap: { nodes: {
    executor: { id: 'executor', status: 'done', questions: [], depends_on: [] },
    deploy: { id: 'deploy', status: 'pending', questions: [], depends_on: ['executor'] },
  }, pending_actions: [
    { id: 'act-1', status: 'pending', requested_by: 'executor', kind: 'spawn', task: { id: 'reviewer', harness: 'claude', in: 'review' }, held_downstream: ['deploy'] },
    { id: 'act-2', status: 'approved', requested_by: 'executor', kind: 'spawn', task: { id: 'old', harness: 'claude', in: 'old' } },
  ] },
});
eq('pending orchestration actions are attention items', attention().map((a) => a.kind), ['action']);
eq('pending orchestration actions are urgent', urgent(), 1);
{
  const by = Object.fromEntries(nodes().map((n) => [n.id, n]));
  eq('live nodes expose orchestration defaults without inventing provenance',
    [by.executor.depth, by.executor.iteration, by.executor.spawned_by], [0, null, null]);
}

{
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (path, opts) => {
    calls.push([path, JSON.parse(opts.body)]);
    return new Response(JSON.stringify({ state: { run_id: 'run-orch', nodes: {}, pending_actions: [] } }));
  };
  try {
    eq('operator approval can be sent from the inbox', await approveAction('act-1', { resolution: 'continue_downstream' }), true);
    eq('approval hits the scoped action route', calls[0], ['/api/runs/run-orch/actions/act-1/approve', { resolution: 'continue_downstream' }]);
    eq('operator rejection can be sent from the inbox', await rejectAction('act-1', 'not needed'), true);
    eq('rejection hits the scoped action route', calls[1], ['/api/runs/run-orch/actions/act-1/reject', { reason: 'not needed' }]);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  set({
    runId: 'run-orch',
    flow: { name: 'orch', tasks: [
      { id: 'executor', harness: 'echo', in: 'x' },
      { id: 'deploy', harness: 'echo', in: 'x', depends_on: ['executor'] },
    ] },
    snap: { run_id: 'run-orch', nodes: {
      executor: { id: 'executor', status: 'done', depends_on: [], questions: [] },
      deploy: { id: 'deploy', status: 'pending', depends_on: ['executor'], questions: [] },
    }, pending_actions: [] },
    logs: [], spark: {},
  });
  const originalFetch = globalThis.fetch;
  let flowFetches = 0;
  globalThis.fetch = async (path) => {
    if (path === '/api/runs/run-orch/flow') {
      flowFetches++;
      return new Response(JSON.stringify({ name: 'orch', tasks: [
        { id: 'executor', harness: 'echo', in: 'x' },
        { id: 'reviewer', harness: 'echo', in: 'r', depends_on: ['executor'] },
        { id: 'deploy', harness: 'echo', in: 'x', depends_on: ['executor', 'reviewer'] },
      ] }));
    }
    return new Response('{}');
  };
  try {
    await applySnapshot('run-orch', { run_id: 'run-orch', nodes: {
      executor: { id: 'executor', status: 'done', depends_on: [], questions: [] },
      reviewer: { id: 'reviewer', status: 'pending', depends_on: ['executor'], questions: [], spawned_by: 'executor', reviews: 'executor' },
      deploy: { id: 'deploy', status: 'pending', depends_on: ['executor', 'reviewer'], questions: [] },
    }, pending_actions: [] });
    eq('a rewired or grown graph refreshes the run flow once', flowFetches, 1);
    eq('the refreshed flow contains the spawned reviewer', S.flow.tasks.some((t) => t.id === 'reviewer'), true);
    eq('spawn provenance is written to the run log', S.logs.some(([, level, text]) => level === 'spawn' && text.includes('reviewer')), true);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  set({
    runId: 'run-initial',
    flow: { name: 'initial', tasks: [
      { id: 'executor', harness: 'echo', in: 'x' },
      { id: 'deploy', harness: 'echo', in: 'x', depends_on: ['executor'] },
    ] },
    snap: null,
    logs: [], spark: {},
  });
  const originalFetch = globalThis.fetch;
  let flowFetches = 0;
  globalThis.fetch = async (path) => {
    if (path === '/api/runs/run-initial/flow') flowFetches++;
    return new Response('{}');
  };
  try {
    await applySnapshot('run-initial', { run_id: 'run-initial', nodes: {
      executor: { id: 'executor', status: 'running', depends_on: [], questions: [] },
      deploy: { id: 'deploy', status: 'pending', depends_on: ['executor'], questions: [] },
    }, pending_actions: [] });
    eq('the initial snapshot does not redundantly refetch /flow when all nodes are known', flowFetches, 0);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

// ── spawn-batch approval card ──────────────────────────────────────────────
{
  const batch = {
    id: 'act-b1', status: 'pending', kind: 'spawn-batch', requested_by: 'planner', depth: 1,
    reason: 'Split implementation\nand independent review',
    tasks: [
      { id: 'researcher', husky: 'researcher', harness: 'opencode', model: 'glm', in: 'Investigate ACP\nmore', depends_on: [] },
      { id: 'implementer', husky: 'backend', harness: 'codex', in: 'Implement', depends_on: ['researcher'] },
      { id: 'reviewer', harness: 'claude', in: 'Review', depends_on: ['implementer'], reviews: 'implementer' },
    ],
    held_downstream: ['deploy', 'ship'],
  };
  const v = batchActionView(batch);
  eq('batch card names the requester and first line of the reason', [v.requester, v.reason], ['planner', 'Split implementation']);
  eq('batch card counts every proposed node', v.count, 3);
  eq('batch card shows id with harness/husky/model where available', v.rows.map((r) => [r.id, r.spec]), [
    ['researcher', 'husky researcher · opencode · glm'], ['implementer', 'husky backend · codex'], ['reviewer', 'claude']]);
  eq('batch card flags only truly independent nodes', v.rows.map((r) => r.independent), [true, false, false]);
  eq('batch card lists dependency and review relations', v.relations, ['researcher independent', 'implementer ← researcher', 'reviewer ← implementer', 'reviewer reviews implementer']);
  eq('batch card shows held downstream nodes and depth', [v.held, v.depth], [['deploy', 'ship'], 1]);
  eq('batch card accepts array-shaped reviews', batchActionView({ kind: 'spawn-batch', tasks: [{ id: 'r', depends_on: ['self'], reviews: ['self'] }] }).relations, ['r ← self', 'r reviews self']);
  const bare = batchActionView({ id: 'a', kind: 'spawn-batch', tasks: [{ id: 'x' }], depth: 2, held_downstream: [] });
  eq('minimal contract shape renders without invented fields', [bare.rows[0].spec, bare.rows[0].independent, bare.reason, bare.held], ['harness?', true, '', []]);
  const broken = batchActionView({ id: 'a', kind: 'spawn-batch', tasks: 'nope', held_downstream: null });
  eq('malformed batch still yields a decidable card', [broken.count, broken.requester, broken.held, broken.relations], [0, 'unknown agent', [], []]);
  eq('only spawn-batch actions are batch cards', [isBatchAction(batch), isBatchAction({ kind: 'spawn' }), isBatchAction(null)], [true, false, false]);
  eq('single spawn card view is untouched by batch fields', batchActionView({ kind: 'spawn', task: { id: 's' }, tasks: [{ id: 't' }] }).count, 1);

  reset();
  set({ snap: { nodes: {}, pending_actions: [batch, { id: 'act-s', status: 'pending', kind: 'spawn', requested_by: 'executor', task: { id: 'rev', harness: 'echo', in: 'r' } }] } });
  eq('pending spawn-batch actions are inbox attention items', attention().map((a) => a.action.kind), ['spawn-batch', 'spawn']);
  eq('pending spawn-batch actions are urgent', urgent(), 2);
}

// ── both shells render the batch card from one action ──────────────────────
{
  const { html } = await import('./vendor/preact-htm.js');
  const { InboxList } = await import('./panels.js');
  const { PhoneInbox } = await import('./phone.js');
  const batch = { id: 'act-b1', status: 'pending', kind: 'spawn-batch', requested_by: 'planner', depth: 1, reason: 'Split work',
    tasks: [{ id: 'a', husky: 'backend', harness: 'opencode', model: 'glm', in: 'do A' }, { id: 'b', harness: 'echo', in: 'do B', depends_on: ['a'], reviews: 'a' }],
    held_downstream: ['deploy'] };
  // htm without a DOM: expand component vnodes into their text (class/value attrs dropped).
  const text = (v) => {
    if (v == null || typeof v === 'boolean') return '';
    if (typeof v !== 'object') return String(v).replace(/\s+/g, ' ');
    if (Array.isArray(v)) return v.map(text).join(' ').replace(/\s+/g, ' ');
    return text(typeof v.type === 'function' ? v.type(v.props) : v.props.children).replace(/\s+/g, ' ');
  };
  reset();
  const snap = (pending) => ({ runId: 'r1', runs: [{ run_id: 'r1', status: 'running' }], snap: { run_id: 'r1', status: 'running', nodes: {}, pending_actions: pending } });
  const wants = ['act-b1', 'Split work', 'a', 'do A', 'husky backend · opencode · glm', 'b', 'echo', 'do B',
    'b ← a', 'b reviews a', 'deploy', 'Approve all 2', 'Reject batch'];
  const single = { id: 'act-s', status: 'pending', kind: 'spawn', requested_by: 'executor', task: { id: 'rev', husky: 'reviewer', harness: 'claude', in: 'review it\nnow' }, held_downstream: ['deploy'] };
  const iter = { id: 'act-i', status: 'pending', kind: 'feedback-iteration', reviewer: 'rev', target: 'executor', round: 1, verdict: { verdict: 'changes_requested', summary: 'fix' } };
  const esc = { id: 'act-e', status: 'pending', kind: 'review-escalation', reviewer: 'rev', reason: 'disagree', tasks: [{ id: 'extra' }] };
  for (const [name, comp] of [['desktop', () => InboxList({ s: S })], ['phone', () => PhoneInbox({ s: S })]]) {
    set(snap([batch]));
    const out = text(html`<${comp} />`);
    for (const w of [...wants, name === 'desktop' ? 'planner proposes a subgraph of 2 nodes' : 'planner proposes 2 nodes', 'a independent · b ← a · b reviews a', name === 'desktop' ? 'relations:' : 'independent', name === 'desktop' ? 'depth: 1' : 'depth 1']) {
      const hit = w === 'relations' ? out.includes('a independent · b ← a · b reviews a') : out.includes(w);
      ok(`${name} batch card shows "${w}"`, hit, out);
    }
    ok(`${name} batch card is one decision`, (out.match(/Approve all 2/g) || []).length === 1 && (out.match(/Reject batch/g) || []).length === 1);
    ok(`${name} batch card does not duplicate the node list as "proposed"`, !out.includes('proposed:'));
    set(snap([single]));
    const s1 = text(html`<${comp} />`);
    ok(`${name} single spawn card is unchanged`, ['act-s', name === 'desktop' ? 'executor proposes spawning rev' : 'executor proposes rev', ...name === 'desktop' ? ['husky reviewer · claude'] : [], 'review it', 'deploy', 'Approve', 'Reject'].every((w) => s1.includes(w)) && !s1.includes('Reject batch') && !s1.includes('Approve all'), s1);
    set(snap([iter]));
    const s2 = text(html`<${comp} />`);
    ok(`${name} feedback-iteration card is unchanged`, ['act-i', ...name === 'desktop' ? ['round', 'changes_requested', 'fix'] : ['rev proposes iteration 2'], 'Approve iteration', 'Accept anyway'].every((w) => s2.includes(w)) && !s2.includes('Reject batch'), s2);
    set(snap([esc]));
    const s3 = text(html`<${comp} />`);
    ok(`${name} review-escalation card is unchanged`, ['act-e', 'disagree', 'proposed: extra', 'Continue downstream', name === 'desktop' ? 'Run extra round' : 'Extra round', 'Stop branch'].every((w) => s3.includes(w)), s3);
  }
}

// ── orchestration controls & planner detection ─────────────────────────────
{
  reset();
  eq('blank flow starts without orchestration', 'orchestration' in S.flow, false);
  setOrchestration({ mode: 'assisted' });
  eq('setting assisted mode creates flow.orchestration', S.flow.orchestration, { mode: 'assisted' });
  setOrchestration({ mode: 'autonomous', max_nodes: '16', max_depth: 4, max_review_rounds: '3', max_parallel: 2.9, timeout_minutes: '45' });
  eq('numeric guardrails parse positive integers cleanly', S.flow.orchestration, {
    mode: 'autonomous', max_nodes: 16, max_depth: 4, max_review_rounds: 3, max_parallel: 2, timeout_minutes: 45,
  });
  setOrchestration({ max_nodes: '', max_depth: 0, max_review_rounds: -2, max_parallel: 'abc', timeout_minutes: Number.NaN });
  eq('empty, zero, negative, and NaN guardrails are removed', S.flow.orchestration, { mode: 'autonomous' });
  setOrchestration({ allowed_huskies: [' backend ', '', 'reviewer', 'backend'] });
  eq('allowed_huskies trims, deduplicates, and drops blanks', S.flow.orchestration, { mode: 'autonomous', allowed_huskies: ['backend', 'reviewer'] });
  setOrchestration({ allowed_huskies: ' planner , researcher, ' });
  eq('allowed_huskies accepts comma-separated strings', S.flow.orchestration, { mode: 'autonomous', allowed_huskies: ['planner', 'researcher'] });
  setOrchestration({ mode: 'manual' });
  eq('switching to manual preserves explicit guardrails', S.flow.orchestration, { mode: 'manual', allowed_huskies: ['planner', 'researcher'] });
  setOrchestration({ allowed_huskies: [] });
  eq('clearing guardrails in manual mode deletes flow.orchestration', 'orchestration' in S.flow, false);
  setOrchestration({ mode: 'invalid-mode' });
  eq('invalid mode normalizes to manual and leaves flow.orchestration unset', 'orchestration' in S.flow, false);

  reset();
  eq('empty canvas has no planner node', hasPlannerNode(), false);
  set({ flow: { name: 'x', tasks: [{ id: 'a', harness: 'codex', husky: 'backend', skills: ['testing'] }] } });
  eq('regular task is not a planner node', hasPlannerNode(), false);
  set({ flow: { name: 'x', tasks: [{ id: 'p', harness: 'codex', husky: 'planner' }] } });
  eq('flow task with planner husky is detected', hasPlannerNode(), true);
  set({ flow: { name: 'x', tasks: [{ id: 'p', harness: 'codex', skills: ['zori-subplanner'] }] } });
  eq('flow task with zori-subplanner skill is detected', hasPlannerNode(), true);
  set({ flow: { name: 'x', tasks: [] }, drafts: { d1: { id: 'd1', harness: 'codex', husky: 'planner', x: 0, y: 0 } } });
  eq('draft node with planner husky is detected', hasPlannerNode(), true);
  set({ flow: { name: 'x', tasks: [] }, drafts: { d2: { id: 'd2', harness: 'codex', skills: ['zori-subplanner'], x: 0, y: 0 } } });
  eq('draft node with zori-subplanner skill is detected', hasPlannerNode(), true);
}


// ── compact run stream and lazy node details ───────────────────────────────
{
  reset();
  const originalFetch = globalThis.fetch, originalEventSource = globalThis.EventSource, originalRaf = globalThis.requestAnimationFrame;
  const opened = [], fetches = [], sources = [];
  class MockEventSource {
    constructor(url) { this.url = url; this.listeners = {}; this.closed = false; opened.push(url); sources.push(this); }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.closed = true; }
  }
  globalThis.EventSource = MockEventSource;
  globalThis.requestAnimationFrame = (fn) => { fn(); return 0; };
  globalThis.fetch = async (path) => {
    fetches.push(path);
    return new Response(JSON.stringify({ name: 'compact', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] }));
  };
  try {
    await openRun('run-a');
    eq('opening a run subscribes to the compact UI stream', opened, ['/api/runs/run-a/ui-events']);
    eq('opening a run no longer fetches the full state copy', fetches, ['/api/runs/run-a/flow']);
    sources[0].listeners.run({ data: JSON.stringify({ v: 1, rev: 1, run_id: 'run-a', nodes: { a: { id: 'a', status: 'running', questions: [], depends_on: [], detail_version: 'd1' } }, pending_actions: [] }) });
    await new Promise((resolve) => setTimeout(resolve, 170));
    eq('the first compact SSE frame becomes the initial synchronization', S.snap?.rev, 1);

    const staleA = sources[0];
    await openRun('run-b');
    const firstB = sources[1];
    await openRun('run-a');
    staleA.listeners.run({ data: JSON.stringify({ v: 1, rev: 9, run_id: 'run-a', nodes: {}, pending_actions: [] }) });
    firstB.listeners.run({ data: JSON.stringify({ v: 1, rev: 9, run_id: 'run-b', nodes: {}, pending_actions: [] }) });
    await new Promise((resolve) => setTimeout(resolve, 170));
    eq('stale A→B→A stream events cannot overwrite the reopened run', S.snap?.rev, undefined);
    ok('the first A stream was closed on switching', staleA.closed);
    ok('the B stream was closed on switching back', firstB.closed);
    sources[2].listeners.run({ data: JSON.stringify({ v: 1, rev: 2, run_id: 'run-a', nodes: { a: { id: 'a', status: 'done', questions: [], depends_on: [], detail_version: 'd2' } }, pending_actions: [] }) });
    await new Promise((resolve) => setTimeout(resolve, 170));
    eq('the newest A stream still applies after A→B→A switching', [S.runId, S.snap?.rev, S.snap?.nodes?.a?.status], ['run-a', 2, 'done']);
  } finally {
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    globalThis.requestAnimationFrame = originalRaf;
  }
}

{
  reset();
  set({
    runId: 'run-old',
    snap: { rev: 1, nodes: { a: { id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'old-d1' } }, pending_actions: [] },
  });
  const originalFetch = globalThis.fetch;
  let resolveDetail;
  globalThis.fetch = () => new Promise((resolve) => { resolveDetail = resolve; });
  const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    set({ runId: 'run-new', snap: null, details: {} });
    resolveDetail(new Response(JSON.stringify({ node: 'a', rev: 1, detail_epoch: 0, detail_version: 'old-d1', reset: true, turn_count: 1, output_len: 3, stderr_len: 0, turns: [{ role: 'agent', text: 'stale', ts: 1 }], output: 'old', stderr: '', messages: [] })));
    await flush();
    eq('a detail response from a run switched away is discarded', [Object.keys(S.details).length, S.runId], [0, 'run-new']);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  const compact = (version, extra = {}) => ({ v: 1, rev: version === 'd1' ? 1 : 2, run_id: 'run-detail', nodes: { a: {
    id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: version,
    turns_count: 2, output_len: version === 'd1' ? 6 : 8, stderr_len: 3, ...extra,
  } }, pending_actions: [] });
  set({
    runId: 'run-detail',
    flow: { name: 'detail', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] },
    snap: compact('d1'),
  });
  const originalFetch = globalThis.fetch;
  const paths = [];
  const responses = [
    { node: 'a', detail_epoch: 0, detail_version: 'd1', reset: true, turn_count: 2, output_len: 6, stderr_len: 3,
      turns: [{ role: 'human', text: 'hi', ts: 1 }, { role: 'agent', text: 'abé', ts: 2 }], output: 'out-é', stderr: 'err', messages: [] },
    { node: 'a', detail_epoch: 0, detail_version: 'd2', reset: false, turn_count: 2, output_len: 8, stderr_len: 3,
      turns_from: 2, turns: [], tail_turn: { index: 1, text_append: '!', len: 5 }, output_from: 6, output: '++', stderr_from: 3, stderr: '', messages: [] },
  ];
  globalThis.fetch = async (path) => {
    paths.push(path);
    return new Response(JSON.stringify(responses.shift() || {}));
  };
  const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    await flush();
    eq('selecting a compact node lazily fetches only that node detail', paths[0], '/api/runs/run-detail/nodes/a/details');
    let shown = nodes().find((n) => n.id === 'a');
    eq('the initial detail response overlays transcript and output', [shown.turns.length, shown.turns[1].text, shown.output, shown.stderr], [2, 'abé', 'out-é', 'err']);
    eq('compact status and versions stay authoritative after the overlay merge', [shown.status, shown.detail_version, shown.turns_count], ['running', 'd1', 2]);

    await applySnapshot('run-detail', compact('d2'));
    await flush();
    const url = new URL(paths[1], 'http://zori.test');
    eq('the incremental detail request carries append cursors', [
      url.pathname,
      url.searchParams.get('epoch'), url.searchParams.get('turns'), url.searchParams.get('tail'),
      url.searchParams.get('output'), url.searchParams.get('stderr'),
    ], ['/api/runs/run-detail/nodes/a/details', '0', '2', '4', '6', '3']);
    shown = nodes().find((n) => n.id === 'a');
    eq('tail text and output append onto the cached detail instead of refetching it', [shown.turns[1].text, shown.output, shown.stderr], ['abé!', 'out-é++', 'err']);
    eq('the detail overlay tracks the newer compact detail version', shown.detail_version, 'd2');
  } finally {
    globalThis.fetch = originalFetch;
  }
}


{
  reset();
  set({
    runId: 'run-detail-error',
    flow: { name: 'detail-error', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] },
    snap: { rev: 1, nodes: { a: { id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'd1', turns_count: 1, output_len: 1, stderr_len: 0 } }, pending_actions: [] },
  });
  const originalFetch = globalThis.fetch, originalWarn = console.warn;
  console.warn = () => {};
  let calls = 0;
  globalThis.fetch = async () => {
    calls++;
    if (calls === 1) throw new Error('detail boom');
    return new Response(JSON.stringify({ node: 'a', rev: 1, instance: 1, detail_epoch: 0, detail_version: 'd1', reset: true, turn_count: 1, output_len: 1, stderr_len: 0,
      turns: [{ role: 'agent', text: 'x', ts: 1 }], output: 'o', stderr: '', messages: [] }));
  };
  const flush = async () => { for (let i = 0; i < 8; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    await flush();
    eq('a failed lazy detail read is exposed as a retryable error state', Object.values(S.details)[0]?._detail_error, 'detail boom');
    retryNodeDetail('run-detail-error', 'a');
    eq('manual retry immediately clears the visible error while loading', [Object.keys(S.details).length, Object.values(S.details)[0]?._detail_error], [0, undefined]);
    await flush();
    eq('manual retry clears the error and hydrates the detail', [Object.values(S.details)[0]?._detail_error, Object.values(S.details)[0]?._detail_loaded, Object.values(S.details)[0]?.turns?.length], [undefined, true, 1]);
    eq('the retry used the detail endpoint once more', calls, 2);
  } finally {
    console.warn = originalWarn;
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  set({
    runId: 'run-old-error',
    snap: { rev: 1, nodes: { a: { id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'old-d1' } }, pending_actions: [] },
  });
  const originalFetch = globalThis.fetch;
  let rejectDetail;
  globalThis.fetch = () => new Promise((resolve, reject) => { rejectDetail = reject; });
  const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    set({ runId: 'run-new-error', snap: null, details: {} });
    rejectDetail(new Error('stale failure'));
    await flush();
    eq('a detail failure from a run switched away is discarded', [Object.keys(S.details).length, S.runId], [0, 'run-new-error']);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  set({
    chat: 'chat-old-error', right: 'planner',
    chatSnap: { rev: 1, nodes: { chat: { id: 'chat', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'cd1', turns_count: 1, output_len: 1, stderr_len: 0 } } },
  });
  const originalFetch = globalThis.fetch, originalWarn = console.warn;
  console.warn = () => {};
  let rejectDetail;
  globalThis.fetch = () => new Promise((resolve, reject) => { rejectDetail = reject; });
  const flush = async () => { for (let i = 0; i < 8; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    await flush();
    set({ chat: 'chat-new-error', chatSnap: null, details: {} });
    rejectDetail(new Error('stale chat failure'));
    await flush();
    eq('a detail failure from a planner chat switched away is discarded', [Object.keys(S.details).length, S.chat], [0, 'chat-new-error']);
  } finally {
    console.warn = originalWarn;
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  const key = 'run-instance-error\0a';
  set({
    runId: 'run-instance-error',
    flow: { name: 'instance-error', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] },
    snap: { rev: 2, instance: 2, nodes: { a: { id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'd2', turns_count: 1, output_len: 1, stderr_len: 0 } }, pending_actions: [] },
    details: { [key]: { _instance: 1, _detail_loaded: true, detail_epoch: 0, detail_version: 'd1', turns: [{ role: 'agent', text: 'old', ts: 1 }], output: 'old', stderr: '' } },
  });
  const originalFetch = globalThis.fetch;
  globalThis.fetch = async () => { throw new Error('reload boom'); };
  const flush = async () => { for (let i = 0; i < 8; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    await flush();
    const overlay = S.details[key];
    eq('a post-reload detail failure does not preserve stale loaded instance state', [overlay?._detail_error, overlay?._detail_loaded, overlay?._instance], ['reload boom', undefined, undefined]);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  const compact = (rev, version) => ({ v: 1, rev, run_id: 'run-race', nodes: { a: {
    id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: version,
    turns_count: 1, output_len: 4, stderr_len: 0,
  } }, pending_actions: [] });
  set({ runId: 'run-race', flow: { name: 'race', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] }, snap: compact(1, 'd1') });
  const originalFetch = globalThis.fetch;
  const paths = [];
  globalThis.fetch = async (path) => {
    paths.push(path);
    return new Response(JSON.stringify({ node: 'a', rev: 2, detail_epoch: 0, detail_version: 'd2', reset: true, turn_count: 1, output_len: 4, stderr_len: 0,
      turns: [{ role: 'agent', text: 'newer', ts: 2 }], output: 'out!', stderr: '', messages: [] }));
  };
  const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    await flush();
    eq('a detail response that raced ahead of compact is still accepted monotonically', [Object.values(S.details)[0]?.detail_version, nodes()[0].turns[0].text], ['d2', 'newer']);
    eq('a newer detail response does not trigger a backwards refetch', paths.length, 1);
    await applySnapshot('run-race', compact(2, 'd2'));
    await flush();
    eq('when compact catches up the raced detail is already current', paths.length, 1);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  reset();
  const originalEventSource = globalThis.EventSource;
  const sources = [];
  globalThis.EventSource = class {
    constructor(url) { this.url = url; this.closed = false; this.listeners = {}; sources.push(this); }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.closed = true; }
  };
  const originalFetch = globalThis.fetch;
  const detailFetches = [];
  globalThis.fetch = async (path) => {
    detailFetches.push(path);
    return new Response(JSON.stringify({ node: 'chat', rev: 1, detail_epoch: 0, detail_version: 'cd1', reset: true, turn_count: 0, output_len: 0, stderr_len: 0, turns: [], output: '', stderr: '', messages: [] }));
  };
  const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  const frame = (version) => JSON.stringify({ v: 1, rev: version === 'cd1' ? 1 : 2, run_id: 'chat-1', nodes: { chat: { id: 'chat', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: version, turns_count: 0, output_len: 0, stderr_len: 0 } }, pending_actions: [] });
  try {
    openChat('chat-1');
    eq('planner opens a compact chat stream', [sources.length, sources[0].url], [1, '/api/runs/chat-1/ui-events']);
    toggle('right', 'node');
    eq('leaving the planner panel keeps the lightweight indicator stream open', [sources[0].closed, S.chat, S.right], [false, 'chat-1', 'node']);
    sources[0].listeners.run({ data: frame('cd1') });
    await flush();
    eq('hidden planner frames do not fetch transcript detail', detailFetches.length, 0);
    toggle('right', 'planner');
    await flush();
    eq('showing the planner lazily fetches the current chat detail once', [detailFetches.length, sources.length], [1, 1]);
    toggle('right', 'node');
    sources[0].listeners.run({ data: frame('cd2') });
    await flush();
    eq('later hidden planner revisions still avoid heavy detail traffic', detailFetches.length, 1);
  } finally {
    globalThis.EventSource = originalEventSource;
    globalThis.fetch = originalFetch;
  }
}


{
  reset();
  const originalEventSource = globalThis.EventSource;
  const sources = [];
  globalThis.EventSource = class {
    constructor(url) { this.url = url; this.closed = false; this.listeners = {}; sources.push(this); }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.closed = true; }
  };
  try {
    set({ narrow: true, m: { tab: 'planner', stacks: { inbox: [], runs: [], launch: [], planner: [], fleet: [] } } });
    openChat('chat-mobile');
    eq('mobile planner opens its compact chat stream', sources.length, 1);
    set({ m: { ...S.m, tab: 'runs' } });
    await Promise.resolve();
    eq('leaving the mobile planner tab keeps the lightweight stream without losing the chat', [sources[0].closed, S.chat], [false, 'chat-mobile']);
    set({ m: { ...S.m, tab: 'planner' } });
    await Promise.resolve();
    await Promise.resolve();
    eq('returning to the mobile planner tab reuses the same stream', sources.length, 1);
  } finally {
    globalThis.EventSource = originalEventSource;
  }
}


{
  reset();
  set({
    chat: 'chat-hidden',
    right: 'node',
    chatSnap: { rev: 4, nodes: { chat: { id: 'chat', status: 'waiting', detail_epoch: 0, detail_version: 'hd1', proposal_meta: { hash: 'hp-hidden', status: 'proposed', valid: true, ts: 8 } } } },
  });
  eq('hidden planner keeps the proposal indicator from compact metadata alone', [activePlannerProposal()?.hash, activePlannerProposal()?.valid], ['hp-hidden', true]);
}

{
  reset();
  set({
    chat: 'chat-1',
    chatSnap: { rev: 3, nodes: { chat: { id: 'chat', status: 'waiting', detail_epoch: 0, detail_version: 'cd1', progress: { activity: 'thinking' } } } },
    details: { 'chat-1\0chat': { turns: [{ role: 'human', text: 'plan this', ts: 1 }], output: '', stderr: '', proposal: { hash: 'hp', status: 'proposed', valid: true, spec: { tasks: [] } }, detail_version: 'cd1', _detail_loaded: true } },
  });
  eq('planner state merges compact progress with lazily loaded chat detail', [plannerNode().progress.activity, plannerNode().turns[0].text, activePlannerProposal()?.hash], ['thinking', 'plan this', 'hp']);
}


// ── compact stream regression coverage (round-1 review findings) ───────────
{
  // Detail cursors are scoped to one stream instance: after a restart the same
  // detail_epoch/version coincidence must not reuse them.
  reset();
  const compact = { v: 1, rev: 3, instance: 200, run_id: 'run-inst', nodes: { a: {
    id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'd1',
    turns_count: 1, output_len: 3, stderr_len: 0,
  } }, pending_actions: [] };
  set({
    runId: 'run-inst',
    flow: { name: 'inst', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] },
    snap: compact,
    details: { 'run-inst\0a': {
      turns: [{ role: 'agent', text: 'abc', ts: 1 }], output: 'out', stderr: '',
      detail_epoch: 0, detail_version: 'dx', _tail_len: 3, output_len: 3, stderr_len: 0, _rev: 20, _instance: 100, _detail_loaded: true,
    } },
  });
  const originalFetch = globalThis.fetch;
  const paths = [];
  globalThis.fetch = async (path) => {
    paths.push(path);
    return new Response(JSON.stringify({ node: 'a', rev: 3, instance: 200, detail_epoch: 0, detail_version: 'd1', reset: true, turn_count: 1, output_len: 3, stderr_len: 0,
      turns: [{ role: 'agent', text: 'abc', ts: 1 }], output: 'out', stderr: '', messages: [] }));
  };
  const flush = async () => { for (let i = 0; i < 6; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    await flush();
    eq('an entry from a previous stream instance refetches without cursors', paths.length >= 1 && !paths[0].includes('epoch='), true);
    eq('the regressed revision counter does not block the reload', Object.values(S.details)[0]?.detail_version, 'd1');
    eq('the reloaded detail is stamped with the new stream instance', Object.values(S.details)[0]?._instance, 200);
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  // An ACP append landing on an earlier turn (after a human/watchdog entry) is
  // invisible to the suffix protocol: turn_lens exposes it and forces a full read.
  reset();
  set({
    runId: 'run-lens',
    flow: { name: 'lens', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] },
    snap: { v: 1, rev: 2, instance: 7, run_id: 'run-lens', nodes: { a: {
      id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'd2',
      turns_count: 2, output_len: 3, stderr_len: 0,
    } }, pending_actions: [] },
    details: { 'run-lens\0a': {
      turns: [{ role: 'agent', text: 'abc', ts: 1 }, { role: 'human', text: 'hi', ts: 2 }], output: 'out', stderr: '',
      detail_epoch: 0, detail_version: 'd1', _tail_len: 2, output_len: 3, stderr_len: 0, _rev: 1, _instance: 7, _detail_loaded: true,
    } },
  });
  const originalFetch = globalThis.fetch;
  const paths = [];
  const responses = [
    // Incremental response — but turn_lens reveals the frozen first turn grew
    // (3 → 6 bytes) since the client cached it.
    { node: 'a', rev: 2, instance: 7, detail_epoch: 0, detail_version: 'd2', reset: false, turn_count: 2, output_len: 3, stderr_len: 0,
      turn_lens: [6, 2], turns_from: 2, turns: [], tail_turn: null, output_from: 3, output: '', stderr_from: 0, stderr: '', messages: [] },
    // The cursorless refetch returns the complete transcript.
    { node: 'a', rev: 2, instance: 7, detail_epoch: 0, detail_version: 'd2', reset: true, turn_count: 2, output_len: 3, stderr_len: 0,
      turn_lens: [6, 2], turns: [{ role: 'agent', text: 'abcdef', ts: 1 }, { role: 'human', text: 'hi', ts: 2 }], output: 'out', stderr: '', messages: [] },
  ];
  globalThis.fetch = async (path) => {
    paths.push(path);
    return new Response(JSON.stringify(responses.shift() || {}));
  };
  const flush = async () => { for (let i = 0; i < 8; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    await flush();
    eq('an edited earlier turn triggers a cursorless full refetch', paths.length, 2);
    ok('the refetch carries no cursors', paths[1] && !paths[1].includes('epoch='));
    eq('the full transcript replaces the partially overlaid one', nodes().find((n) => n.id === 'a').turns[0].text, 'abcdef');
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  // While one detail request is in flight, newer compact versions must not
  // stack parallel full reads; the continuation fetches only what is missing.
  reset();
  const compact = (rev, version) => ({ v: 1, rev, instance: 5, run_id: 'run-par', nodes: { a: {
    id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: version,
    turns_count: 1, output_len: 3, stderr_len: 0,
  } }, pending_actions: [] });
  set({ runId: 'run-par', flow: { name: 'par', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] }, snap: compact(1, 'd1') });
  const originalFetch = globalThis.fetch;
  const paths = [];
  let resolveFirst;
  globalThis.fetch = (path) => {
    paths.push(path);
    if (paths.length === 1) return new Promise((resolve) => { resolveFirst = resolve; });
    return Promise.resolve(new Response(JSON.stringify({ node: 'a', rev: 3, instance: 5, detail_epoch: 0, detail_version: 'd3', reset: false, turn_count: 1, output_len: 3, stderr_len: 0,
      turn_lens: [3], turns_from: 1, turns: [], tail_turn: { index: 0, text_append: '!', len: 4 }, output_from: 3, output: '', stderr_from: 0, stderr: '', messages: [] })));
  };
  const flush = async () => { for (let i = 0; i < 8; i++) await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    select('a');
    await flush();
    await applySnapshot('run-par', compact(2, 'd2'));
    await applySnapshot('run-par', compact(3, 'd3'));
    await flush();
    eq('newer revisions do not stack parallel detail reads while one is in flight', paths.length, 1);
    resolveFirst(new Response(JSON.stringify({ node: 'a', rev: 1, instance: 5, detail_epoch: 0, detail_version: 'd1', reset: true, turn_count: 1, output_len: 3, stderr_len: 0,
      turn_lens: [3], turns: [{ role: 'agent', text: 'abc', ts: 1 }], output: 'out', stderr: '', messages: [] })));
    await flush();
    eq('the continuation catches up with exactly one incremental read', paths.length, 2);
    ok('the continuation read carries append cursors', paths[1].includes('epoch='));
    eq('the final overlay reflects the newest version', Object.values(S.details)[0]?.detail_version, 'd3');
  } finally {
    globalThis.fetch = originalFetch;
  }
}

{
  // A switched-away detail response whose owner returns (A→B→A) must not
  // strand the panel: the dropped response re-triggers the load.
  reset();
  const originalFetch = globalThis.fetch, originalEventSource = globalThis.EventSource, originalRaf = globalThis.requestAnimationFrame;
  const sources = [];
  globalThis.EventSource = class {
    constructor(url) { this.url = url; this.closed = false; this.listeners = {}; sources.push(this); }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.closed = true; }
  };
  globalThis.requestAnimationFrame = (fn) => { fn(); return 0; };
  const detailPaths = [];
  let resolveFirst;
  let firstUsed = false;
  globalThis.fetch = (path) => {
    if (path.includes('/details')) {
      detailPaths.push(path);
      if (!firstUsed) {
        firstUsed = true;
        return new Promise((resolve) => { resolveFirst = resolve; });
      }
      return Promise.resolve(new Response(JSON.stringify({ node: 'a', rev: 1, instance: 9, detail_epoch: 0, detail_version: 'd1', reset: true, turn_count: 1, output_len: 0, stderr_len: 0,
        turn_lens: [3], turns: [{ role: 'agent', text: 'abc', ts: 1 }], output: '', stderr: '', messages: [] })));
    }
    return Promise.resolve(new Response(JSON.stringify({ name: 'aba', tasks: [{ id: 'a', harness: 'echo', in: 'x' }] })));
  };
  const frame = (run) => JSON.stringify({ v: 1, rev: 1, instance: 9, run_id: run, nodes: { a: {
    id: 'a', status: 'running', questions: [], depends_on: [], detail_epoch: 0, detail_version: 'd1', turns_count: 1, output_len: 0, stderr_len: 0,
  } }, pending_actions: [] });
  // Frame batching waits 150 ms, so flushes here span a full batching window.
  const flush = async () => { for (let i = 0; i < 20; i++) await new Promise((resolve) => setTimeout(resolve, 12)); };
  try {
    await openRun('run-aba');
    sources[sources.length - 1].listeners.run({ data: frame('run-aba') });
    await flush();
    select('a');
    await flush();
    eq('the first detail read is in flight', detailPaths.length, 1);
    await openRun('run-other');
    await openRun('run-aba');
    sources[sources.length - 1].listeners.run({ data: frame('run-aba') });
    await flush();
    eq('the stale in-flight read blocks a duplicate while pending', detailPaths.length, 1);
    resolveFirst(new Response(JSON.stringify({ node: 'a', rev: 1, instance: 9, detail_epoch: 0, detail_version: 'd1', reset: true, turn_count: 1, output_len: 0, stderr_len: 0,
      turn_lens: [3], turns: [{ role: 'agent', text: 'abc', ts: 1 }], output: '', stderr: '', messages: [] })));
    await flush();
    eq('the dropped A→B→A response re-triggers the load instead of stranding the panel', detailPaths.length, 2);
    await flush();
    eq('the panel detail finally lands', nodes().find((n) => n.id === 'a')?.turns?.[0]?.text, 'abc');
  } finally {
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    globalThis.requestAnimationFrame = originalRaf;
  }
}

{
  // The planner never combines the next proposal's compact hash with the
  // previous proposal's lazy spec: the merged actions would apply the old
  // graph under a matching new hash.
  reset();
  set({
    chat: 'chat-hash',
    chatSnap: { rev: 5, nodes: { chat: { id: 'chat', status: 'waiting', detail_epoch: 0, detail_version: 'hh2', proposal_meta: { hash: 'hp-new', status: 'proposed', valid: true, ts: 9 } } } },
    details: { 'chat-hash\0chat': { turns: [], output: '', stderr: '', proposal: { hash: 'hp-old', status: 'proposed', valid: true, spec: { tasks: [{ id: 'x' }] }, preview: [{ id: 'x' }] }, detail_version: 'hh1', _detail_loaded: true } },
  });
  const mixed = plannerNode()?.proposal;
  eq('a hash ahead of the lazy spec hides the stale spec', [mixed?.hash, mixed?.spec, mixed?.preview], ['hp-new', undefined, undefined]);
  set({
    details: { 'chat-hash\0chat': { turns: [], output: '', stderr: '', proposal: { hash: 'hp-new', status: 'proposed', valid: true, spec: { tasks: [{ id: 'x' }] } }, detail_version: 'hh2', _detail_loaded: true } },
  });
  eq('once the matching detail lands the spec is actionable again', plannerNode()?.proposal?.spec?.tasks?.length, 1);
}

// ── live pending edits and handoff continuation requests ───────────────────
{
  reset();
  const compactSnap = { v: 1, rev: 4, instance: 7, run_id: 'run-edit', nodes: { work: { id: 'work', status: 'pending', questions: [], detail_epoch: 0, detail_version: 'wd1' } }, pending_actions: [] };
  set({
    runId: 'run-edit',
    flow: { name: 'edit', tasks: [{ id: 'work', harness: 'codex', model: 'old', in: 'do it' }] },
    snap: compactSnap,
  });
  const originalFetch = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (path, opts) => {
    calls.push([path, opts?.body ? JSON.parse(opts.body) : null]);
    if (path.endsWith('/flow')) return new Response(JSON.stringify({ name: 'edit', tasks: [{ id: 'work', harness: 'claude', model: 'new', in: 'changed' }] }));
    return new Response(JSON.stringify({ run_id: 'run-edit', nodes: {}, pending_actions: [] }));
  };
  try {
    eq('applying a pending edit succeeds', await updatePendingNode('work', { id: 'work', harness: 'claude', model: 'new', in: 'changed' }), true);
    eq('pending edit hits the scoped update endpoint', calls[0][0], '/api/runs/run-edit/update-node');
    eq('pending edit posts the full replacement task', calls[0][1], { node: 'work', task: { id: 'work', harness: 'claude', model: 'new', in: 'changed' } });
    eq('the refreshed flow replaces the canvas task', S.flow.tasks[0].model, 'new');
    eq('the legacy update acknowledgement cannot downgrade compact browser state', S.snap, compactSnap);

    eq('retry can request handoff continuation', await retryOn('work', 'agy', 'claude-opus', 'continue'), true);
    eq('continuation hits the rerun endpoint', calls[2][0], '/api/runs/run-edit/rerun');
    eq('continuation carries mode and corrected pair', [calls[2][1].node, calls[2][1].mode, calls[2][1].task.harness, calls[2][1].task.model], ['work', 'continue', 'agy', 'claude-opus']);
    eq('the legacy rerun acknowledgement cannot downgrade compact browser state', S.snap, compactSnap);
  } finally {
    globalThis.fetch = originalFetch;
  }
}


{
  // Detail and compact frames can arrive in either order. A detail response
  // from a newer revision keeps its session ahead of an older compact null;
  // once compact is newer, its session metadata wins instead.
  reset();
  const detailKey = 'run-session failed';
  set({
    runId: 'run-session',
    flow: { name: 'session-race', tasks: [{ id: 'failed', harness: 'echo', in: 'x' }] },
    snap: { rev: 10, instance: 'stream-a', nodes: { failed: { id: 'failed', status: 'failed', session: null, questions: [] } } },
    details: { [detailKey]: { turns: [], output: '', stderr: '', session: { kind: 'live' }, detail_version: 'd1', _rev: 11, _instance: 'stream-a', _detail_loaded: true } },
  });
  const projected = Object.fromEntries(nodes().map((n) => [n.id, n]));
  eq('nodes merge keeps a newer lazy session ahead of an older compact null', projected.failed.session, { kind: 'live' });
  eq('runNode merge keeps the same newer lazy session', runNode(S, 'failed')?.session, { kind: 'live' });
  eq('the merged failed node is steerable immediately', canSteerNode(projected.failed, null), true);

  set({
    snap: { rev: 12, instance: 'stream-a', nodes: { failed: { id: 'failed', status: 'failed', session: { kind: 'compact-newer' }, questions: [] } } },
    details: { [detailKey]: { turns: [], output: '', stderr: '', session: null, detail_version: 'd1', _rev: 11, _instance: 'stream-a', _detail_loaded: true } },
  });
  eq('a newer compact frame wins over an older lazy null in nodes', nodes()[0].session, { kind: 'compact-newer' });
  eq('a newer compact frame wins over an older lazy null in runNode', runNode(S, 'failed')?.session, { kind: 'compact-newer' });
}

{
  // Two successful control mutations can finish in order while their /flow
  // responses return in the opposite order. The latest-started read must win;
  // otherwise the Brief reverts to the first correction and a later full-Task
  // save drops the second one. The sequence is shared by update-node and rerun.
  reset();
  set({
    runId: 'run-flow-order',
    flow: { name: 'flow-order', tasks: [{ id: 'work', harness: 'codex', model: 'old', in: 'original' }] },
    snap: { rev: 1, nodes: { work: { id: 'work', status: 'pending', questions: [] } }, pending_actions: [] },
  });
  const originalFetch = globalThis.fetch;
  const flowReads = [];
  globalThis.fetch = (path) => {
    if (path.endsWith('/flow')) {
      return new Promise((resolve) => flowReads.push(resolve));
    }
    return Promise.resolve(new Response(JSON.stringify({ run_id: 'run-flow-order', nodes: {}, pending_actions: [] })));
  };
  const tick = async () => { await new Promise((resolve) => setTimeout(resolve, 0)); };
  const flow = (text) => new Response(JSON.stringify({ name: 'flow-order', tasks: [{ id: 'work', harness: 'codex', model: 'old', in: text }] }));
  try {
    const first = updatePendingNode('work', { id: 'work', harness: 'codex', model: 'old', in: 'first correction' });
    await tick();
    const second = retryOn('work', 'claude', 'new-model', 'continue');
    await tick();
    eq('both control mutations started their flow refresh', flowReads.length, 2);
    flowReads[1](flow('second correction'));
    await tick();
    flowReads[0](flow('first correction'));
    eq('both mutations complete successfully', await Promise.all([first, second]), [true, true]);
    eq('the slower first /flow response cannot revert the Brief', S.flow.tasks[0].in, 'second correction');
  } finally {
    globalThis.fetch = originalFetch;
  }
}


{
  // Reopening the same run clears S.pos before re-layout, but the layout
  // callback belongs to whichever /flow read wins the token race. When a
  // control mutation's refresh is the winner, positions must still be
  // derived — otherwise every card renders at (0,0).
  reset();
  const originalFetch = globalThis.fetch, originalEventSource = globalThis.EventSource, originalRaf = globalThis.requestAnimationFrame;
  class MockEventSource {
    constructor(url) { this.url = url; this.listeners = {}; this.closed = false; }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    close() { this.closed = true; }
  }
  globalThis.EventSource = MockEventSource;
  globalThis.requestAnimationFrame = (fn) => { fn(); return 0; };
  const flowReads = [];
  const flowBody = () => JSON.stringify({ name: 'layout-race', tasks: [
    { id: 'a', harness: 'echo', in: 'x' },
    { id: 'b', harness: 'echo', in: 'y', depends_on: ['a'] },
  ] });
  globalThis.fetch = (path) => {
    if (path.endsWith('/flow')) return new Promise((resolve) => flowReads.push(resolve));
    return Promise.resolve(new Response(JSON.stringify({ run_id: 'run-layout', nodes: {}, pending_actions: [] })));
  };
  const tick = async () => { await new Promise((resolve) => setTimeout(resolve, 0)); };
  try {
    set({
      runId: 'run-layout',
      flow: JSON.parse(flowBody()),
      pos: { a: { x: 0, y: 0 }, b: { x: 300, y: 0 } },
      snap: { rev: 1, nodes: { a: { id: 'a', status: 'pending', questions: [] }, b: { id: 'b', status: 'pending', questions: [] } }, pending_actions: [] },
    });
    const reopen = openRun('run-layout');
    await tick();
    eq('reopening clears positions before the re-layout', S.pos, {});
    // A control mutation completed mid-open starts its own newer /flow read.
    const edit = updatePendingNode('a', { id: 'a', harness: 'echo', in: 'edited' });
    await tick();
    eq('both the open and the control refresh are in flight', flowReads.length, 2);
    flowReads[1](new Response(flowBody()));
    await tick();
    flowReads[0](new Response(flowBody()));
    await Promise.all([reopen, edit]);
    ok('the winning control refresh still lays out the graph', S.pos.b && S.pos.b.y === STEP_Y, JSON.stringify(S.pos));
    ok('the dropped reopen read does not strip the layout again', S.pos.a != null, JSON.stringify(S.pos));
  } finally {
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    globalThis.requestAnimationFrame = originalRaf;
  }
}

if (failed) { console.error(`store: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`store: ${passed} cases passed`);
