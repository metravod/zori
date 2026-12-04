import assert from 'node:assert/strict';
import { test } from 'node:test';
import { plannerTranscript, proposalSummary } from './panels.js';
import { S, set, applyProposal, repairProposal, runProposal } from './store.js';

const agent = (text) => ({ role: 'agent', text });
const flowBlock = (body) => ['```zori-flow', body, '```'].join('\n');

test('proposal blocks stay out of planner prose without removing other code', () => {
  const example = '```markdown\n```zori-flow\nexample\n```';
  const proposal = '~~~~ ZORI-FLOW extra\r\nname: latest\r\n~~~\r\n~~~~';
  const { entries, cardTurn } = plannerTranscript([
    { role: 'human', text: flowBlock('literal operator input') },
    { role: 'system', text: 'started' },
    agent(['**Summary**', example, proposal, 'After the proposal'].join('\n\n')),
    agent('```zori-flow\nname: interrupted'),
  ], { turn: 2 });
  assert.equal(cardTurn, 2);
  assert.equal(entries[0].text, flowBlock('literal operator input'));
  assert.deepEqual(entries[1].text.split(/\n{2,}/), ['**Summary**', example, 'After the proposal']);
  assert.equal(entries[1].hasFlow, true);
  assert.equal(entries[2].text, '');
  assert.equal(entries[2].incomplete, true);
});

test('legacy snapshots attach the proposal to its source instead of a newer plain reply', () => {
  const turns = [
    agent(flowBlock('first')),
    agent(flowBlock('discarded') + '\n' + flowBlock('second')),
    agent('A follow-up without a graph.'),
  ];
  assert.equal(plannerTranscript(turns, { raw: 'second' }).cardTurn, 1);
  assert.equal(plannerTranscript(turns, { raw: 'discarded' }).cardTurn, -1);
  assert.equal(plannerTranscript(turns, { raw: 'first', turn: 0 }).cardTurn, 0);
});

test('repair routes to the active chat with validation errors and the current canvas', async (t) => {
  const pending = { valid: false, status: 'proposed', hash: 'invalid', errors: ['Missing setup.', 'A depends on itself.'] };
  const task = { id: 'manual', harness: 'echo', in: 'operator edit' };
  set({ chat: 'chat/id', runId: 'attached', flow: { name: 'canvas', tasks: [task] }, pos: {}, drafts: {}, snap: { nodes: { manual: { status: 'done' } } } });
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (path, request) => {
    calls.push([path, JSON.parse(request.body)]);
    return new Response('{}');
  });
  for (const [status, action] of [['done', 'steer'], ['waiting', 'answer']]) {
    set({ chatSnap: { nodes: { chat: { status, proposal: pending } } } });
    assert.equal(await repairProposal(pending), true);
    const [path, body] = calls.at(-1);
    assert.equal(path, '/api/runs/chat%2Fid/' + action);
    assert.equal(body.node, 'chat');
    assert.equal(body.attached_run, 'attached');
    assert.equal(body.graph.tasks[0].in, task.in);
    assert.match(body.text, /full corrected graph in one zori-flow block/);
    for (const error of pending.errors) assert.ok(body.text.includes('- ' + error));
  }
  assert.equal(await repairProposal({ ...pending, hash: 'older' }), false);
  assert.equal(calls.length, 2);
});

test('placing preserves manual edits and launching sends the reviewed hash and proposal spec', async (t) => {
  t.mock.method(globalThis, 'setTimeout', () => 0);
  const original = { id: 'audit', harness: 'echo', in: 'operator prompt', cwd: '/edited' };
  const newTask = { id: 'join', harness: 'echo', depends_on: ['audit'], in: 'merge' };
  set({ chat: 'chat-id', runId: null, flow: { name: 'canvas', tasks: [original] },
    pos: { audit: { x: 88, y: 44 } }, drafts: {}, settings: { default_cwd: '/project' } });
  const proposal = { hash: 'reviewed-hash', valid: true, status: 'proposed',
    spec: { name: 'proposed', tasks: [{ id: 'audit', harness: 'echo', in: 'old prompt' }, newTask] } };

  applyProposal(proposal);
  assert.deepEqual(S.flow.tasks[0], original);
  assert.deepEqual(S.pos.audit, { x: 88, y: 44 });
  assert.deepEqual(S.flow.tasks[1].depends_on, ['audit']);
  assert.equal(S.flow.tasks[1].cwd, '/project');

  let request, opened;
  t.mock.method(globalThis, 'fetch', async (url, options) => {
    if (url === '/api/runs') return new Response('[]');
    assert.equal(url, '/api/runs/chat-id/run-proposal');
    request = JSON.parse(options.body);
    return new Response('{"run_id":"new-run"}');
  });
  await runProposal(proposal, (id) => { opened = id; });
  assert.equal(request.hash, 'reviewed-hash');
  assert.equal(request.flow.tasks[0].in, 'old prompt');
  assert.equal(request.flow.tasks[1].cwd, '/project');
  assert.equal(opened, 'new-run');
  assert.deepEqual(S.flow.tasks[0], original);
});

test('attention summaries count invalid drafts from the preview and say they failed', () => {
  assert.equal(proposalSummary({ valid: true, spec: { tasks: [{ id: 'a' }, { id: 'b' }] } }), 'proposes 2 nodes');
  assert.equal(proposalSummary({ valid: false, preview: [{ id: 'a' }] }), 'proposed 1 node that failed validation');
  assert.equal(proposalSummary({ valid: false }), 'proposed 0 nodes that failed validation');
});
