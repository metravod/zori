// Run: node web/settings.test.mjs
// Tests for settings, cwd propagation and graph serialization.
import { serverTask, proposedTask, layout, STEP_Y } from './graph.js';
import * as store from './store.js';
import { addCentered } from './panels.js';
import { canvasApi } from './canvas.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

// ── serverTask cwd handling ───────────────────────────────
eq('serverTask keeps cwd',
  serverTask({ id: 'n', harness: 'coddy', cwd: '/tmp/A' }),
  { id: 'n', harness: 'coddy', cwd: '/tmp/A', in: '' });

eq('serverTask drops empty cwd',
  serverTask({ id: 'n', harness: 'coddy', cwd: '' }),
  { id: 'n', harness: 'coddy', in: '' });

eq('serverTask drops null cwd',
  serverTask({ id: 'n', harness: 'coddy', cwd: null }),
  { id: 'n', harness: 'coddy', in: '' });

eq('serverTask drops undefined cwd',
  serverTask({ id: 'n', harness: 'coddy', cwd: undefined }),
  { id: 'n', harness: 'coddy', in: '' });

// ── proposed node cwd fallbacks ───────────────────────────
eq('proposal new node uses default_cwd when absent',
  proposedTask({ id: 'a', harness: 'coddy' }, '/tmp/A', null),
  { id: 'a', harness: 'coddy', cwd: '/tmp/A' });

eq('proposal new node keeps its own cwd over default',
  proposedTask({ id: 'a', harness: 'coddy', cwd: '/tmp/B' }, '/tmp/A', null),
  { id: 'a', harness: 'coddy', cwd: '/tmp/B' });

eq('proposal merge keeps existing node cwd',
  proposedTask({ id: 'a', harness: 'coddy' }, '/tmp/A', { task: { cwd: '/tmp/C' } }),
  { id: 'a', harness: 'coddy', cwd: '/tmp/C' });

eq('proposal merge keeps existing node cwd even when proposal has one',
  proposedTask({ id: 'a', harness: 'coddy', cwd: '/tmp/B' }, '/tmp/A', { task: { cwd: '/tmp/C' } }),
  { id: 'a', harness: 'coddy', cwd: '/tmp/C' });

// ── layout keeps custom cwd in tasks ──────────────────────
const withCwd = [{ id: 'a', harness: 'coddy', cwd: '/tmp/A' }];
const la = layout(withCwd);
eq('layout preserves cwd', withCwd[0].cwd, '/tmp/A');
eq('layout yields positions', la.a, { x: 0, y: 0 });

// Exercise the actual store, not just an example graph literal.
const originalTimeout = globalThis.setTimeout, originalFetch = globalThis.fetch;
globalThis.setTimeout = () => 0; // suppress toast expiry / canvas fit in Node
const reset = (tasks = [], runId = null) => store.set({ runId, snap: null, flow: { name: 'old', cwd: '/flow', tasks }, pos: {}, drafts: {}, settings: { default_cwd: '/tmp/A' } });
reset();
store.addNode({ id: 'a', harness: 'probe', x: 0, y: 0 });
store.set({ settings: { default_cwd: '/tmp/B' } });
store.addNode({ id: 'b', harness: 'probe', x: 300, y: 0 });
eq('manual nodes freeze their creation folder', store.S.flow.tasks.map(t => t.cwd), ['/tmp/A', '/tmp/B']);
store.updateDraft('b', { cwd: '/custom' });
eq('draft edit reaches serialized task', serverTask(store.S.flow.tasks[1]).cwd, '/custom');
for (const runId of [null, 'live']) {
  const tasks = [{ id: 'old', harness: 'probe', workspace: 'flow', in: 'keep' }];
  reset(tasks, runId);
  if (runId) store.set({ snap: { nodes: { old: { status: 'done' } } } });
  store.applyProposal({ spec: { tasks: [{ id: 'old', cwd: '/wrong' }, { id: 'own', harness: 'probe', cwd: '/own' }, { id: 'new', harness: 'probe' }] } });
  eq(`legacy merge keeps missing cwd (${runId})`, store.S.flow.tasks[0], tasks[0]);
  eq(`legacy flow metadata unchanged (${runId})`, store.S.flow.cwd, '/flow');
  const added = runId ? Object.values(store.S.drafts) : store.S.flow.tasks.slice(1);
  eq(`merge resolves new cwd synchronously (${runId})`, added.map(t => t.cwd), ['/own', '/tmp/A']);
}
eq('helper preserves absent legacy cwd even against explicit proposal', proposedTask({ id: 'old', cwd: '/wrong' }, '/default', { task: { id: 'old' } }), { id: 'old' });
reset([{ id: 'old', harness: 'probe' }]);
store.applyProposal({ spec: { tasks: [{ id: 'old', depends_on: ['new'] }, { id: 'new', harness: 'probe' }] } });
eq('compose merge serializes dependency from new to old', serverTask(store.S.flow.tasks[0]).depends_on, ['new']);
reset();
store.applyProposal({ spec: { tasks: [{ id: 'a', harness: 'probe' }, { id: 'b', harness: 'probe', cwd: '/own' }] } });
eq('empty canvas proposal resolves cwd', store.S.flow.tasks.map(t => t.cwd), ['/tmp/A', '/own']);
// Without a live canvas element (the phone shell), Fleet click-add still places nodes at free spots.
reset();
canvasApi.el = { isConnected: false };
addCentered('probe', 'm');
addCentered('probe', 'm');
eq('phone fleet fallback stacks free spots', store.S.flow.tasks.map((t) => [t.x, t.y]), [[0, 0], [0, STEP_Y]]);
canvasApi.el = null;
// Saving failures preserve the last confirmed setting and release loading.
globalThis.fetch = async () => new Response('disk full', { status: 500 });
try { await store.saveSettings('/tmp/B'); ok('save rejects failure', false); } catch (e) { eq('save exposes failure', e.message, 'disk full'); }
eq('save failure preserves setting', store.S.settings.default_cwd, '/tmp/A');
eq('save failure releases loading', store.S.settingsLoading, false);
let finish;
globalThis.fetch = () => new Promise(r => { finish = r; });
const pending = store.saveSettings('raw');
try { await store.saveSettings('other'); ok('duplicate rejected', false); } catch { ok('duplicate rejected', true); }
finish(new Response(JSON.stringify({ default_cwd: '/normalized' })));
await pending;
eq('save trusts server normalized path', store.S.settings.default_cwd, '/normalized');
// A successful rerun refreshes the spec; failed edits remain retryable.
reset([{ id: 'a', harness: 'probe', cwd: '/old' }], 'live');
globalThis.fetch = async p => new Response(JSON.stringify(p.endsWith('/flow') ? { tasks: [{ id: 'a', cwd: '/edited' }] } : { nodes: {} }));
eq('rerun reports success', await store.rerun('a', { id: 'a', cwd: '/edited' }), true);
eq('rerun refreshes client spec', store.S.flow.tasks[0].cwd, '/edited');
globalThis.fetch = async () => new Response('invalid edit', { status: 400 });
eq('rerun reports rejected edit', await store.rerun('a', { id: 'a' }), false);
// SSE can advance the run before a queued control response reaches the UI.
const queued = { nodes: { a: { status: 'queued' } } };
const finished = { nodes: { a: { status: 'done', output: 'new' } } };
globalThis.fetch = async p => {
  if (p.endsWith('/flow')) return new Response(JSON.stringify({ tasks: [{ id: 'a' }] }));
  store.set({ snap: finished });
  return new Response(JSON.stringify(queued));
};
await store.rerun('a');
eq('late queued acknowledgement keeps newer live status', store.S.snap, finished);
// Phone inbox rejection uses the existing proposal-close endpoint and closes the card optimistically.
let seenPath, seenBody;
globalThis.fetch = async (path, opts) => { seenPath = path; seenBody = JSON.parse(opts.body); return new Response(JSON.stringify({ ok: true })); };
store.set({ chat: 'chat-1', chatSnap: { nodes: { chat: { proposal: { hash: 'h1', status: 'proposed' } } } } });
await store.rejectProposal({ hash: 'h1' });
eq('reject proposal posts to the chat run endpoint', seenPath, '/api/runs/chat-1/reject-proposal');
eq('reject proposal sends the chat node', seenBody, { node: 'chat' });
eq('reject proposal closes the local card', store.S.chatSnap.nodes.chat.proposal.status, 'rejected');
globalThis.fetch = originalFetch; globalThis.setTimeout = originalTimeout;

if (failed) { console.error(`settings: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`settings: ${passed} cases passed`);
