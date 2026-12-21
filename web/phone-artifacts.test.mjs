import test from 'node:test';
import assert from 'node:assert/strict';
import { nodeArtifacts } from './panels.js';
import { runMeta } from './phone.js';

test('artifacts use the node output and preserve an existing first prompt once', () => {
  const n = { id: 'review', status: 'done', task: { in: 'Check it' }, output: 'Final report',
    turns: [{role: 'human', text: 'Check it'}, {role: 'agent', text: 'Reviewed'}],
    review_verdict: {verdict:'approved', round:1, target:'build', findings:['No issues']} };
  const [output, review, chat] = nodeArtifacts(n);
  assert.deepEqual([output.name, review.name, chat.name], ['review-output.md', 'review.md', 'conversation.md']);
  assert.equal(output.text, n.output);
  assert.ok(review.text.includes('No issues'));
  assert.equal(chat.text.split('Check it').length, 2);
  assert.equal(nodeArtifacts({...n, output: ''})[0].text, 'Reviewed');
});

test('no empty artifacts or invented reports for an unfinished node', () => {
  assert.deepEqual(nodeArtifacts({ id:'draft' }), []);
  const [chat, log] = nodeArtifacts({id:'test',status:'failed',task:{in:'Run tests'},
    turns:[{role:'agent',text:'Testing'}],stderr:'Timeout'});
  assert.ok(chat.text.includes('Run tests'));
  assert.equal(log.text,'Timeout');
});

test('live pipeline duration uses seconds', () => {
  assert.equal(runMeta({runId:'r',flow:{tasks:[]},drafts:{},snap:{status:'running',created_at:100}}, 150).elapsed, 50);
});
