import test from 'node:test';
import assert from 'node:assert/strict';
import { set, S, focusNode, select } from './store.js';
import { activityOf } from './canvas.js';

test('desktop • a mode request is scoped to the selected run and node', () => {
  set({ runId: 'fixture', snap: { nodes: {} }, sel: [], right: null });
  focusNode('alpha', 'Brief');
  assert.equal(S.right, 'node');
  assert.deepEqual(S.sel, ['alpha']);
  assert.deepEqual(S.nodeTabRequest, { runId: 'fixture', id: 'alpha', tab: 'Brief' });
  const request = S.nodeTabRequest;
  set({ snap: { nodes: {} } });
  assert.equal(S.nodeTabRequest, request);
  focusNode('alpha');
  assert.equal(S.nodeTabRequest.tab, 'Transcript');
  select('beta', true);
  assert.deepEqual(S.sel, ['alpha', 'beta']);
  assert.equal(S.nodeTabRequest, null);
});
test('desktop • show a pending question ahead of a live operation', () => {
  const n = {status: 'running', progress: {activity: 'Read web/graph.js'}};
  assert.equal(activityOf(n), 'Read web/graph.js');
  assert.equal(activityOf({...n, questions:[{text:'Which branch?'}]}), 'asks: Which branch?');
  assert.equal(activityOf({status:'pending',depends_on:['a','b']}), 'waits for a, b');
  assert.equal(activityOf({status:'failed',stderr_preview:'Missing fixture\nstack'}), 'Missing fixture');
});
