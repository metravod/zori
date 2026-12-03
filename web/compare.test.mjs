import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { askText, groupIdeas, metricsLine, segments } from './compare.js';
import { S, set, openAnalysis, closeAnalysis, fetchCompare } from './store.js';

const fixture = JSON.parse(readFileSync(new URL('../tests/fixtures/compare-report.json', import.meta.url)));

test('group order follows kind and source order, even when the fixture differs', () => {
  const groups = groupIdeas(fixture);
  assert.deepEqual(groups.map(({ key, ideas }) => [key, ideas.map((i) => i.id)]), [
    ['shared', ['i1']], ['partial', ['i2']], ['orphan:claude-opus', ['i4']], ['orphan:codex-gpt', ['i3']],
  ]);
  const partial = fixture.ideas[1];
  const ideas = [partial, { ...partial, id: 'longer', quotes: [...partial.quotes, partial.quotes[0]] }];
  assert.deepEqual(groupIdeas({ sources: [], ideas })[0].ideas.map((i) => i.id), ['longer', 'i2']);
  assert.equal(ideas[0], partial);
});

test('segments use half-open UTF-16 offsets over the full raw output', () => {
  const text = '🛷 a — **b** end';
  assert.deepEqual(segments(text, [{ id: 'q', kind: 'shared', start: 3, end: 12 }]), [
    { text: '🛷 ' }, { id: 'q', kind: 'shared', text: 'a — **b**' }, { text: ' end' },
  ]);
  for (const source of fixture.sources) {
    const ranges = fixture.ideas.flatMap((i) => i.quotes.filter((q) => q.source === source.id).map((q) => ({ ...q, id: i.id, kind: i.kind })));
    const runs = segments(source.output, ranges);
    assert.equal(runs.map((s) => s.text).join(''), source.output);
    assert.equal(runs.filter((s) => s.id).length, ranges.filter((q) => q.match !== 'none').length);
  }
});

test('overlaps merge transitively retaining first idea, adjacent marks stay separate', () => {
  const ranges = [
    { id: 'first', kind: 'partial', start: 5, end: 8 },
    { id: 'second', start: 1, end: 4 }, { id: 'bridge', start: 3, end: 6 },
    { id: 'adjacent', kind: 'shared', start: 8, end: 9 },
    { id: 'missing', match: 'none', start: 0, end: 1 }, { start: null, end: null },
    { start: -1, end: 2 }, { start: 0, end: 30 },
  ];
  assert.deepEqual(segments('0123456789', ranges), [
    { text: '0' }, { id: 'first', kind: 'partial', text: '1234567' },
    { id: 'adjacent', kind: 'shared', text: '8' }, { text: '9' },
  ]);
  assert.equal(ranges[1].end, 4);
});

test('Ask attributes verbatim multiline selections and leaves plain questions alone', () => {
  assert.equal(askText({ question: 'Why?' }), 'Why?');
  assert.equal(askText({ quote: 'x', source: 'release analysis', output: true, question: 'Why?' }),
    '> x\n— from `release analysis` output\n\nWhy?');
  for (const source of ['pi', 'compare analysis', 'compare chat']) {
    assert.equal(askText({ quote: '**x**\n\n y', source, question: 'Why?' }),
      '> **x**\n> \n>  y\n— from `' + source + '`' + (source === 'pi' ? ' output' : '') + '\n\nWhy?');
  }
});

test('metrics prefer available snapshot figures independently', () => {
  assert.equal(metricsLine(fixture.sources[0]), '3m 32s · 2 turns · 1 attempt');
  assert.equal(metricsLine(fixture.sources[0], { turns: [] }), '3m 32s · 0 turns · 1 attempt');
  assert.equal(metricsLine(fixture.sources[0], { turns: [{}], attempts: [{ started_at: 10, ended_at: 24 }] }),
    '14s · 1 turn · 1 attempt');
});

test('report GET uses the active run and node, guards races and exposes real errors', async (t) => {
  set({ runId: 'r/1', flow: { tasks: [{ id: 'judge', view: 'compare' }] }, snap: { nodes: { judge: {} } } });
  openAnalysis('judge');
  assert.deepEqual(S.analysis, { node: 'judge', view: 'idea', idea: null, report: null, chat: false });
  let resolve;
  const fetch = t.mock.method(globalThis, 'fetch', () => new Promise((r) => { resolve = r; }));
  const pending = fetchCompare('judge');
  assert.equal(fetch.mock.calls[0].arguments[0], '/api/runs/r%2F1/compare/judge');
  fetch.mock.mockImplementation(async () => Response.json(fixture));
  await fetchCompare('judge');
  resolve(Response.json({ state: 'missing' }));
  await pending;
  assert.deepEqual(S.analysisData, fixture);
  fetch.mock.mockImplementation(async () => new Response('unknown run', { status: 404 }));
  await fetchCompare('judge');
  assert.equal(S.analysisError, 'unknown run');
  assert.equal(fetch.mock.calls.length, 3);
  closeAnalysis();
  assert.equal(S.analysisData, null);
});
