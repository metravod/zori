import test from 'node:test';
import assert from 'node:assert/strict';
import {
  ARTIFACT_PREVIEW_LIMIT,
  artifactDownloadName,
  artifactFileUrl,
  canRerunNode,
  chatExportText,
  nodeArtifacts,
  nodeDraftKey,
  textBytes,
  verdictArtifactText,
} from './panels.js';

test('A9 • generated artifacts are real, non-empty and UTF-8 faithful', () => {
  const n = {
    id: 'peer-review', status: 'failed', output: '# Отчёт\n\nГотово.',
    stderr: 'ошибка: fixture failed',
    task: { in: 'Проверь кириллицу' },
    turns: [
      { role: 'human', text: 'Проверь кириллицу' },
      { role: 'agent', text: 'Промежуточный ответ' },
      { role: 'human', text: 'Проверь кириллицу' },
    ],
    review_verdict: { verdict: 'changes_requested', round: 3, target: 'implementation', summary: 'Нужны правки', findings: ['Исправить таблицу'] },
  };
  const items = nodeArtifacts(n);
  assert.deepEqual(items.map((f) => f.name), ['peer-review-output.md', 'review.md', 'conversation.md', 'stderr.txt']);
  assert.equal(items[0].text, n.output);
  assert.ok(items[1].text.includes('round' ) || items[1].text.includes('Round 3'));
  assert.ok(items[1].text.includes('Исправить таблицу'));
  assert.ok(items[2].text.includes('Промежуточный ответ'));
  assert.equal(items[2].text.split('Проверь кириллицу').length - 1, 2, 'the initial assignment is not duplicated, later repetition is preserved');
  assert.equal(items[3].text, n.stderr);
  assert.equal(textBytes('текст'), 10);
  for (const file of items) assert.ok(file.text.trim(), `${file.name} must not be empty`);
});

test('A9 • empty nodes explain themselves by having no invented artifacts', () => {
  assert.deepEqual(nodeArtifacts({ id: 'empty', status: 'pending', output: '', stderr: ' \n', turns: [] }), []);
  assert.deepEqual(nodeArtifacts({ id: 'blank', status: 'done', output: '  ', turns: [{ role: 'agent', text: '' }] }), []);
});

test('A9 • download names and URLs are encoded safely', () => {
  for (const [input, want] of [
    ['report.md', 'report.md'],
    ['../..//secret.txt', 'secret.txt'],
    ['...hidden', 'hidden'],
    ['a/b\\c*d?.txt', 'a_b_c_d_.txt'],
    ['', 'artifact.txt'],
  ]) assert.equal(artifactDownloadName(input), want);
  for (const name of ['../..//secret.txt', 'a/b\\c*d?.txt']) {
    const safe = artifactDownloadName(name);
    assert.ok(!/[\\/\0]/.test(safe));
    assert.ok(!safe.startsWith('.'));
  }
  assert.equal(
    artifactFileUrl('run/with space', 'node/кириллица', 'tasks/n/r0/err.txt'),
    '/api/runs/run%2Fwith%20space/nodes/node%2F%D0%BA%D0%B8%D1%80%D0%B8%D0%BB%D0%BB%D0%B8%D1%86%D0%B0/artifact?path=tasks%2Fn%2Fr0%2Ferr.txt',
  );
  assert.equal(ARTIFACT_PREVIEW_LIMIT, 1024 * 1024);
});

test('A9 • verdict export keeps round, target, summary and findings', () => {
  const text = verdictArtifactText({ verdict: 'blocked', round: 2, target: 'node-b', summary: 'Стоп', findings: [{ severity: 'high', file: 'x.rs', line: 4, message: 'broken' }] });
  assert.ok(text.includes('blocked'));
  assert.ok(text.includes('Round 2'));
  assert.ok(text.includes('node-b'));
  assert.ok(text.includes('Стоп'));
  assert.ok(text.includes('high · x.rs · 4 · broken'));
});

test('A7 • composer draft keys isolate run, node and question', () => {
  const base = nodeDraftKey('run-a', 'same-id', 'q1');
  assert.notEqual(base, nodeDraftKey('run-b', 'same-id', 'q1'));
  assert.notEqual(base, nodeDraftKey('run-a', 'other-id', 'q1'));
  assert.notEqual(base, nodeDraftKey('run-a', 'same-id', 'q2'));
  assert.notEqual(nodeDraftKey('run-a', 'same-id', undefined), base);
});

test('A8 • rerun actions mirror backend-rerunnable terminal states only', () => {
  for (const status of ['done', 'failed', 'stale', 'skipped', 'stopped']) {
    assert.equal(canRerunNode({ status }), true, status);
  }
  for (const status of ['pending', 'queued', 'running', 'supervising', 'waiting']) {
    assert.equal(canRerunNode({ status }), false, status);
  }
});

test('A6 • chat export inserts the assignment only when the first turn is not an exact copy', () => {
  const exact = chatExportText({ task: { in: 'Task' }, turns: [{ role: 'human', text: 'Task' }] });
  assert.equal(exact.split('Task').length - 1, 1);
  const whitespace = chatExportText({ task: { in: 'Task' }, turns: [{ role: 'human', text: 'Task ' }] });
  assert.ok(whitespace.startsWith('## Task\n\nTask\n\n## human\n\nTask '), 'whitespace-different text is not an exact duplicate');
});
