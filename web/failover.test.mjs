import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  FAILURE_CLASS_LABELS, failureClassLabel, failoverVerdictLabel,
  splitCandidate, formatPair, formatCandidateLabel,
  retryAfterText, decisionExpiresText,
  openFailoverForNode, isFailoverWaiting,
  pendingFailoverBlockers, formatPendingFailoverLabel,
  skippedBlockers, formatSkippedReason,
  eligibleFleetPairs, effectiveFailoverSummary,
} from './failover.js';
import {
  S, set, newCanvas, applySnapshot, setFailover, decideFailover, unblockNode,
} from './store.js';

test('failover • class labels, verdict labels, first-slash candidate splitting and timestamps', () => {
  assert.equal(Object.keys(FAILURE_CLASS_LABELS).length, 10);
  assert.equal(failureClassLabel('provider_quota'), 'Quota');
  assert.equal(failureClassLabel('provider_account'), 'Provider account');
  assert.equal(failureClassLabel('content_policy'), 'Content policy');
  assert.equal(failureClassLabel('config'), 'Configuration');
  assert.equal(failureClassLabel('workspace'), 'Workspace');
  assert.equal(failureClassLabel('timeout'), 'Timeout');
  assert.equal(failureClassLabel('transient'), 'Transient');
  assert.equal(failureClassLabel('crash'), 'Crash');
  assert.equal(failureClassLabel('incomplete'), 'Incomplete');
  assert.equal(failureClassLabel('stopped'), 'Stopped');
  assert.equal(failureClassLabel('future_reason'), 'future_reason');

  assert.equal(failoverVerdictLabel('failover-rejected'), 'Failover declined');
  assert.equal(failoverVerdictLabel('failover-timeout'), 'Failover decision expired');
  assert.equal(failoverVerdictLabel('other'), null);

  assert.deepEqual(splitCandidate('opencode/zai-coding-plan/glm-5.1'), {
    harness: 'opencode',
    model: 'zai-coding-plan/glm-5.1',
  });
  assert.deepEqual(splitCandidate('claude'), { harness: 'claude', model: null });
  assert.equal(formatCandidateLabel('opencode/zai-coding-plan/glm-5.1'), 'opencode · zai-coding-plan/glm-5.1');
  assert.equal(formatPair('claude', null), 'claude · Default model');

  const nowMs = 1_800_000_000_000;
  assert.equal(retryAfterText(null, nowMs), null);
  assert.equal(retryAfterText(0, nowMs), null);
  assert.equal(retryAfterText(1_799_999_000, nowMs), 'Expected reset time has passed');
  assert.match(retryAfterText(1_800_003_600, nowMs), /^Expected provider reset /);

  assert.equal(decisionExpiresText(1_800_000_000, 0), null);
  assert.equal(decisionExpiresText(1_800_000_000, null), null);
  assert.match(decisionExpiresText(1_800_000_000, 600), /^Decision expires /);
});

test('failover • transitive pending blockers and skipped blocker diagnosis respect allow_missing and Done', () => {
  const snap = {
    pending_actions: [
      { id: 'act-1', kind: 'failover', status: 'pending', node: 'A', candidates: ['codex/gpt-5'] },
      { id: 'act-2', kind: 'failover', status: 'pending', node: 'X', candidates: ['codex/gpt-5'] },
      { id: 'act-old', kind: 'failover', status: 'approved', node: 'D' },
    ],
  };
  const allNodes = [
    { id: 'A', status: 'waiting', depends_on: [], task: {} },
    { id: 'X', status: 'waiting', depends_on: [], task: {} },
    { id: 'D', status: 'done', depends_on: [], task: {} },
    { id: 'B', status: 'pending', depends_on: ['A'], task: {} },
    { id: 'C', status: 'pending', depends_on: ['B', 'X', 'D'], task: {} },
    { id: 'E', status: 'pending', depends_on: ['A'], task: { allow_missing: ['A'] } },
  ];
  assert.equal(openFailoverForNode(snap, 'A')?.id, 'act-1');
  assert.equal(openFailoverForNode(snap, 'D'), null);
  assert.equal(isFailoverWaiting(snap, allNodes[0]), true);

  assert.deepEqual(pendingFailoverBlockers('B', allNodes, snap), ['A']);
  assert.deepEqual(pendingFailoverBlockers('C', allNodes, snap), ['A', 'X']);
  assert.deepEqual(pendingFailoverBlockers('E', allNodes, snap), []);
  assert.equal(formatPendingFailoverLabel(['A', 'X'], true), 'Waiting for failover on A +1');
  assert.equal(formatPendingFailoverLabel(['A', 'X'], false), 'Waiting for failover on A, X');

  const skippedGraph = [
    { id: 'impl', status: 'failed', metrics: { last_failure: { class: 'provider_quota', summary: 'Quota reached' } } },
    { id: 'lint', status: 'stopped', metrics: {} },
    { id: 'review', status: 'skipped', depends_on: ['impl', 'lint'], task: {} },
    { id: 'relaxed', status: 'skipped', depends_on: ['impl'], task: { allow_missing: ['impl'] } },
  ];
  const sb = skippedBlockers(skippedGraph[2], skippedGraph);
  assert.deepEqual(sb.map((b) => b.id), ['impl', 'lint']);
  assert.equal(formatSkippedReason([sb[0]]), 'Skipped because impl failed · Quota');
  assert.equal(formatSkippedReason(sb), 'Skipped because impl failed · Quota (+1 more)');
  assert.deepEqual(skippedBlockers(skippedGraph[3], skippedGraph), []);
});

test('failover • Fleet pair filtering excludes non-agent, non-model, failed and offered pairs while allowing same-harness alternate model', () => {
  const harnesses = [
    { id: 'claude', is_agent: true, supports_model: true },
    { id: 'opencode', is_agent: true, supports_model: true },
    { id: 'echo', is_agent: false, supports_model: false },
    { id: 'fixed', is_agent: true, supports_model: false },
  ];
  const fleet = [
    { harness: 'claude', model: 'bad' },
    { harness: 'claude', model: 'good' },
    { harness: 'claude', model: 'sonnet' },
    { harness: 'opencode', model: 'zai-coding-plan/glm-5.1' },
    { harness: 'echo', model: 'x' },
    { harness: 'fixed', model: 'y' },
  ];

  const r1 = eligibleFleetPairs({ fleet, harnesses, excludePairs: ['claude/bad', 'claude/good'] });
  assert.deepEqual(r1.pairs.map((p) => p.candidate), ['claude/sonnet', 'opencode/zai-coding-plan/glm-5.1']);
  assert.equal(r1.emptyReason, null);

  const r2 = eligibleFleetPairs({ fleet, harnesses, excludePairs: ['claude/bad', 'claude/good'], query: 'glm-5.1' });
  assert.deepEqual(r2.pairs.map((p) => p.candidate), ['opencode/zai-coding-plan/glm-5.1']);

  const r3 = eligibleFleetPairs({ fleet, harnesses, excludePairs: ['claude/bad', 'claude/good'], query: 'nope' });
  assert.equal(r3.pairs.length, 0);
  assert.match(r3.emptyReason, /No Fleet pairs match/);

  const r4 = eligibleFleetPairs({ fleet: [{ harness: 'claude', model: 'bad' }], harnesses, excludePairs: ['claude/bad'] });
  assert.equal(r4.pairs.length, 0);
  assert.match(r4.emptyReason, /already listed or excluded/);

  // Fail closed when the harness catalog has not loaded yet
  const rLoading = eligibleFleetPairs({ fleet, harnesses: [], excludePairs: [] });
  assert.deepEqual(rLoading.pairs, []);
  assert.equal(rLoading.totalEligible, 0);
  assert.equal(rLoading.loadingCatalog, true);
  assert.match(rLoading.emptyReason, /Loading harness catalog/);
});

test('failover • draft policy edits preserve order, max_handoffs=0 and task overrides; locked on started runs', () => {
  newCanvas();
  set({
    flow: {
      name: 'draft',
      tasks: [{ id: 'a', harness: 'claude', in: 'hi', failover: { mode: 'off' } }],
    },
  });
  let pol = effectiveFailoverSummary(S);
  assert.equal(pol.mode, 'ask');
  assert.equal(pol.maxHandoffs, 2);
  assert.equal(pol.taskOverrideCount, 1);

  setFailover({ mode: 'auto', to: ['claude/sonnet', 'opencode/zai-coding-plan/glm-5.1'], max_handoffs: 0 });
  pol = effectiveFailoverSummary(S);
  assert.equal(pol.mode, 'auto');
  assert.deepEqual(pol.to, ['claude/sonnet', 'opencode/zai-coding-plan/glm-5.1']);
  assert.equal(pol.maxHandoffs, 0);
  assert.equal(pol.isAutoWithoutCandidates, false);
  assert.deepEqual(S.flow.tasks[0].failover, { mode: 'off' });

  setFailover({ to: [] });
  assert.equal(effectiveFailoverSummary(S).isAutoWithoutCandidates, true);

  // Locked when runId is active
  set({ runId: 'run-1' });
  setFailover({ mode: 'off' });
  assert.equal(effectiveFailoverSummary(S).mode, 'auto');
  newCanvas();
});

test('failover • decideFailover deduplicates in-flight clicks, reconciles 409/400, preserves compact SSE and clears on SSE close', async (t) => {
  newCanvas();
  const baseSnap = {
    run_id: 'r-fo',
    rev: 1,
    instance: 'i1',
    status: 'running',
    nodes: { impl: { id: 'impl', status: 'waiting', harness: 'claude', model: 'bad' } },
    pending_actions: [
      { id: 'act-1', kind: 'failover', status: 'pending', node: 'impl', candidates: ['claude/good'], same_pair_retry: true },
    ],
  };
  set({ runId: 'r-fo', snap: baseSnap, flow: { name: 'fo', tasks: [{ id: 'impl', harness: 'claude', model: 'bad', in: 'do' }] } });

  const calls = [];
  let releaseApprove;
  t.mock.method(globalThis, 'fetch', async (url, init) => {
    calls.push({ url, body: init?.body ? JSON.parse(init.body) : null });
    if (url.endsWith('/actions/act-1/approve')) {
      await new Promise((r) => { releaseApprove = r; });
      return Response.json({ status: 'approved', state: { run_id: 'r-fo', nodes: { impl: { id: 'impl', status: 'legacy-should-not-overwrite' } } } });
    }
    return Response.json({});
  });

  // Double-click / Inbox+NodePanel simultaneous submit only sends ONE HTTP request
  const p1 = decideFailover('act-1', 'approve', { candidate: 'claude/good' });
  const p2 = decideFailover('act-1', 'approve', { candidate: 'claude/good' });
  assert.equal((await p2).duplicate, true);
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].body, { candidate: 'claude/good' });
  assert.equal(S.failoverOps['r-fo:act-1'].busy, true);

  releaseApprove();
  assert.equal((await p1).ok, true);
  // Legacy `state` in response must NOT overwrite S.snap!
  assert.equal(S.snap.nodes.impl.status, 'waiting');
  // Compact SSE frame closes action and prunes failoverOps
  await applySnapshot('r-fo', {
    ...baseSnap,
    rev: 2,
    nodes: { impl: { id: 'impl', status: 'running', harness: 'claude', model: 'good' } },
    pending_actions: [],
  });
  assert.equal(S.failoverOps['r-fo:act-1'], undefined);

  // 409 conflict reconciles /actions and reports "Decision already resolved" only after confirmation
  set({ snap: baseSnap });
  t.mock.method(globalThis, 'fetch', async (url) => {
    if (url.endsWith('/actions/act-1/reject')) return new Response(JSON.stringify({ error: 'already resolved' }), { status: 409 });
    if (url.endsWith('/actions')) return Response.json([{ id: 'act-1', status: 'approved' }]);
    return Response.json({});
  });
  const conflictRes = await decideFailover('act-1', 'reject', { reason: 'leave failed' });
  assert.equal(conflictRes.ok, false);
  assert.equal(conflictRes.resolved, true);
  assert.equal(S.failoverOps['r-fo:act-1'].error, 'Decision already resolved');

  // 403 forbidden also reconciles /actions: marks resolved when already closed, or re-enables with 403 error if still open
  set({ failoverOps: {} });
  let actionsCalls = 0;
  t.mock.method(globalThis, 'fetch', async (url) => {
    if (url.endsWith('/actions/act-1/approve')) return new Response(JSON.stringify({ error: 'operator access required' }), { status: 403 });
    if (url.endsWith('/actions')) {
      actionsCalls++;
      return Response.json([{ id: 'act-1', status: 'approved' }]);
    }
    return Response.json({});
  });
  const forbiddenResolved = await decideFailover('act-1', 'approve', { candidate: 'claude/good' });
  assert.equal(actionsCalls, 1);
  assert.equal(forbiddenResolved.ok, false);
  assert.equal(forbiddenResolved.resolved, true);
  assert.equal(S.failoverOps['r-fo:act-1'].error, 'Decision already resolved');

  set({ failoverOps: {} });
  actionsCalls = 0;
  t.mock.method(globalThis, 'fetch', async (url) => {
    if (url.endsWith('/actions/act-1/approve')) return new Response(JSON.stringify({ error: 'operator access required' }), { status: 403 });
    if (url.endsWith('/actions')) {
      actionsCalls++;
      return Response.json([{ id: 'act-1', status: 'pending' }]);
    }
    return Response.json({});
  });
  const forbiddenOpen = await decideFailover('act-1', 'approve', { candidate: 'claude/good' });
  assert.equal(actionsCalls, 1);
  assert.equal(forbiddenOpen.ok, false);
  assert.equal(forbiddenOpen.status, 403);
  assert.equal(forbiddenOpen.resolved, undefined);
  assert.equal(S.failoverOps['r-fo:act-1'].busy, false);
  assert.equal(S.failoverOps['r-fo:act-1'].error, 'operator access required');

  // 400 invalid candidate keeps action open and shows server error
  set({ failoverOps: {} });
  t.mock.method(globalThis, 'fetch', async (url) => {
    if (url.endsWith('/actions/act-1/approve')) return new Response(JSON.stringify({ error: 'candidate not in fleet' }), { status: 400 });
    return Response.json([]);
  });
  const badRes = await decideFailover('act-1', 'approve', { candidate: 'bad/pair' });
  assert.equal(badRes.ok, false);
  assert.equal(badRes.resolved, undefined);
  assert.equal(S.failoverOps['r-fo:act-1'].busy, false);
  assert.equal(S.failoverOps['r-fo:act-1'].error, 'candidate not in fleet');

  // unblockNode posts {node, without} and refreshes /flow
  const unblockCalls = [];
  t.mock.method(globalThis, 'fetch', async (url, init) => {
    unblockCalls.push({ url, body: init?.body ? JSON.parse(init.body) : null });
    if (url.endsWith('/flow')) return Response.json({ name: 'fo', tasks: [] });
    return Response.json({ run_id: 'r-fo' });
  });
  const ub = await unblockNode('review', ['impl']);
  assert.equal(ub.ok, true);
  assert.deepEqual(unblockCalls[0], { url: '/api/runs/r-fo/unblock', body: { node: 'review', without: ['impl'] } });

  // router.rs registers failover.js
  const router = readFileSync(new URL('../src/ui/router.rs', import.meta.url), 'utf8');
  assert.ok(router.includes('("failover.js", include_str!("../../web/failover.js"))'));

  newCanvas();
});
