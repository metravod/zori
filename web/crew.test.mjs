import { test } from 'node:test';
import assert from 'node:assert/strict';
import { setTimeout as delay } from 'node:timers/promises';
import { readFileSync } from 'node:fs';
import { html, render } from './vendor/preact-htm.js';
import { S, set, applySnapshot, newCrew, newCanvas, validMemberId, toggleRecipient,
  addNode, saveMember, syncCrew, crewAction, openQuestionCount, createCrew,
  CREW_LINK_TTL_MS, crewMessageRoute, nextCrewLinks, pruneCrewLinks,
  previewCrewMessage, clearCrewPreview } from './store.js';
import { layout, foldedGraph, STEP_X, STEP_Y } from './graph.js';
import { filterRuns, crewBadge } from './desktop.js';
import { Card, memberStatus, usageLabel } from './canvas.js';
import { NodePanel } from './panels.js';
import { TeamChat, address, mentionAt, messagePayload, replyTo, messageFiles,
  artifactUrl, previewKind, openAttempt, attemptUrl, attemptNode, integrationInfo, parseNumstat,
  WorkspacePanel } from './crew.js';

const members = [{ id: 'dev', harness: 'echo', role: 'Backend' }, { id: 'qa_1', harness: 'echo' }];
const draft = { body: 'Review this @qa', to: ['dev'], new_session: true };
const response = data => Response.json(data);
const runId = 'team/1';
function start() {
  newCrew();
  set({ runId, flow: { ...S.flow, name: 'Test', tasks: members }, pos: layout(members, true) });
}
function snapshot(version, msg, inv = 0, instance = 'first') {
  return { instance, rev: version, kind: 'crew', nodes: Object.fromEntries(members.map(n => [n.id,
    { ...n, status: 'done', resumable: false, questions: [] }])),
    crew: { version, last_message_seq: msg, last_invocation_seq: inv, queues: {}, active_invocations: {},
      active_chains: [], auto_paused: false, artifacts_count: 0 } };
}
async function until(check) {
  for (let i = 0; i < 150; i++) { if (check()) return; await delay(10); }
  assert.fail('timed out waiting for ' + check);
}

test('Crew names and explicit @ completion, chip removal, Reply and UTF-8 limits', () => {
  for (const id of ['user','operator','system','self','all','-a','_a','a.b','Dev','a'.repeat(41)]) {
    assert.equal(validMemberId(id), false);
  }
  for (const bad of ['me@dev', '@-abc', '@A', '@a.b', '@aa!', '@' + 'x'.repeat(41)]) assert.equal(mentionAt(bad), null);
  assert.deepEqual(mentionAt('hello @'), { start: 6, end: 7, query: '' });
  const completed = address(draft, 'qa_1', mentionAt(draft.body));
  assert.deepEqual(completed.to, ['dev', 'qa_1']);
  assert.deepEqual(messagePayload(replyTo(completed, { author: 'dev', id: 'msg-1' }), members), {
    body: 'Review this', new_session: true, reply_to: 'msg-1', to: ['dev','qa_1'],
  });
  assert.equal(messagePayload({ ...draft, body: '🌱'.repeat(4097) }, members), null);
  assert.ok(messagePayload({ ...draft, body: '🌱'.repeat(4096) }, members));
  assert.equal(messagePayload({ ...draft, to: [] }, members), null);
  assert.equal(messagePayload({ ...draft, to: ['gone'] }, members), null);
  start();
  toggleRecipient('dev'); toggleRecipient('qa_1'); toggleRecipient('dev');
  assert.deepEqual(S.crewCompose.to, ['qa_1']);
  assert.equal(S.right, 'crew-chat');
  newCanvas();
  assert.deepEqual(S.crewCompose.to, []);
  assert.equal(S.right, null);
});

test('Crew grid respects saved positions, bypasses DAG folding and leaves Pipeline unchanged', () => {
  const tasks = Array.from({ length: 7 }, (_, i) => ({ id: 'm' + i }));
  tasks[6].pos = { x: 0, y: 0 };
  const p = layout(tasks, true);
  assert.deepEqual(p.m0, { x: STEP_X, y: 0 });
  assert.deepEqual(p.m2, { x: 0, y: STEP_Y });
  assert.deepEqual(p.m6, tasks[6].pos);
  assert.equal(new Set(Object.values(p).map(v => JSON.stringify(v))).size, 7);
  assert.deepEqual(foldedGraph(tasks, [['m0','m1']], [{}], { isCrew: true }), { nodes: tasks, edges: [], rels: [] });
  assert.equal(layout(tasks).m2.y, 0);
  assert.deepEqual(filterRuns([{ kind: 'chat' }, { chat_title: 'legacy' }, { kind: 'crew' }]), [{ kind: 'crew' }]);
  assert.match(crewBadge({ kind: 'crew', crew_paused: true }), /paused/);
  assert.match(crewBadge({ kind: 'crew', crew_active: 2 }), /2 working/);
});

test('Crew member creation omits DAG fields and edits preserve unrelated task settings', async t => {
  start();
  assert.equal(S.flow.crew.max_parallel, 2);
  addNode({ harness: 'echo', from: 'dev', x: 0, y: 0, depends_on: ['dev'] });
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, init) => {
    if (!init) return response(S.flow);
    calls.push([url, JSON.parse(init.body)]);
    return response({ ok: true });
  });
  await saveMember({ ...S.crewMember, id: 'review', role: 'Reviewer', read_only: true });
  assert.deepEqual(calls[0], ['/api/runs/team%2F1/patch', { add: [{ id:'review', harness:'echo', role:'Reviewer',
    read_only:true, in:'', pos:{ x:0, y:STEP_Y } }] }]);
  const task = { ...members[0], read_only: false, in: '', env: { LANG:'C' }, skills:['review'] };
  await saveMember(task, 'dev');
  assert.deepEqual(calls[1], ['/api/runs/team%2F1/update-node', { node: 'dev', task }]);
  await crewAction('pause', { paused: true });
  assert.deepEqual(calls[2], ['/api/runs/team%2F1/crew/pause', { paused: true }]);
});

test('SSE fan-out coalesces requests, drains pages and reloads after instance replacement', async t => {
  start();
  let release;
  const gate = new Promise(resolve => { release = resolve; });
  const urls = [];
  t.mock.method(globalThis, 'fetch', async url => {
    urls.push(url);
    if (urls.length === 1) await gate;
    const after = Number(url.split('=').at(-1));
    const seq = after + 2;
    return response({ messages: [{ id:'msg-' + seq, seq }], artifacts: { a: { id:'a' } },
      has_more: after === 2, next_after_seq: seq });
  });
  await applySnapshot(runId, snapshot(1, 2));
  await applySnapshot(runId, snapshot(2, 4));
  await applySnapshot(runId, snapshot(3, 6));
  assert.deepEqual(urls, ['/api/runs/team%2F1/crew/messages?after_seq=0']);
  release();
  await until(() => S.crewCursor.msgSeq === 6);
  assert.deepEqual(S.crewCursor.messages.map(m => m.seq), [2,4,6]);
  assert.deepEqual(urls.map(url => url.split('=').at(-1)), ['0','2','4']);
  await applySnapshot(runId, snapshot(4, 6));
  assert.equal(urls.length, 3);
  await applySnapshot(runId, snapshot(4, 2, 0, 'restart'));
  await until(() => S.crewCursor.msgSeq === 2);
  assert.equal(urls.at(-1), urls[0]);
  assert.deepEqual(S.crewCursor.messages.map(m => m.seq), [2]);
});

test('mutable invocations settle at identical seq, errored pages retry and stale responses cannot cross runs', async t => {
  start();
  let state = 'running', fail = true, late;
  t.mock.method(globalThis, 'fetch', async url => {
    if (url.includes('/messages')) return new Promise(resolve => { late = resolve; });
    if (fail) return Response.json({ error: 'recoverable' }, { status: 503 });
    return response({ invocations: [{ id: 'inv-1', seq: 1, status: state }], next_after_seq: 1 });
  });
  await applySnapshot(runId, snapshot(1, 0, 1));
  await until(() => S.crewCursor.errors.invocations);
  fail = false;
  await syncCrew();
  assert.equal(S.crewCursor.invocations[0].status, 'running');
  state = 'done';
  await applySnapshot(runId, snapshot(2, 1, 1));
  await until(() => S.crewCursor.invocations[0].status === 'done');
  assert.equal(S.crewCursor.invocations.length, 1);
  newCanvas();
  late(response({ messages: [{ id: 'm1', seq: 1 }], next_after_seq: 1 }));
  await delay(0);
  assert.equal(S.crewCursor, null);
});

test('attempt isolation, explicit artifact links, queue, waiting barrier and compact usage', () => {
  const n = { ...members[0], output:'other attempt', stderr:'old', turns:[{}], status:'done' };
  assert.equal(attemptNode(n, { attempt:'r0' }).output, '');
  assert.equal(attemptUrl(runId, { member:'dev', invocation:'inv-1' }), '/api/runs/team%2F1/nodes/dev/details?invocation=inv-1');
  assert.equal(artifactUrl(runId, 'art-7'), '/api/runs/team%2F1/crew/artifacts/art-7');
  const catalog = { a: { name:'output.md' }, b: { name:'changes.diff' } };
  assert.deepEqual(messageFiles({ artifacts:['b'] }, catalog), [catalog.b]);
  assert.deepEqual(messageFiles({ artifacts:['a'] }, { a:{kind:'output', name:'output.md', bytes:380} }), []);
  assert.deepEqual(messageFiles({ artifacts:['a','b'] }, catalog).map(previewKind), ['markdown','diff']);
  const status = memberStatus(n, { queues:{dev:['inv-2']}, waiting_replies:{dev:1} });
  assert.equal(status.status, 'waiting');
  assert.equal(status.queued, 1);
  assert.equal(usageLabel({ tokens:{input:1000,output:400,cached:900}, cost_usd:0.05 }), '1.4k tok · $0.05');
});


test('worktree integration chips and trunk numstat formatting', () => {
  assert.equal(integrationInfo({ status:'integrated', to:'abcdef123456' }).label, 'Integrated · abcdef12');
  assert.equal(integrationInfo({ status:'conflict', conflict_files:['a','b'] }).label, 'Conflict · 2 files');
  assert.equal(integrationInfo({ status:'discarded' }).label, 'Discarded · archived');
  assert.equal(integrationInfo({ status:'error', error:'merge exploded' }).title, 'merge exploded');
  assert.deepEqual(parseNumstat(['3\t2\tsrc/a.js', '-\t-\tbin/x', 'bad']), [
    { added:3, deleted:2, binary:false, path:'src/a.js' },
    { added:null, deleted:null, binary:true, path:'bin/x' },
  ]);
});

test('workspace panel renders trunk diff, member divergence and posts conflict/land/migration actions', async t => {
  start();
  set({ crewWorkspace: { workspace:'worktree', idle:true, git_repo:true, checkout_dirty:[], integration_blockers:{} },
    crewTrunk: { target:'main', base_commit:'1111111111', trunk_head:'2222222222', upstream_synced_at:null,
      diffstat:['4\t1\tsrc/app.js', '-\t-\tassets/logo.png'],
      members:[{ id:'dev', branch:'zori/run/dev', path:'/run/worktrees/dev', exists:true, ahead:2, behind:1 }],
      integration_blockers:{ dev:{ since_invocation:'inv-9', status:'conflict', conflict_files:['src/app.js'], error:null, fix_attempts:1 } } } });
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, init) => {
    calls.push([url, init && JSON.parse(init.body)]);
    return response({ ok:true, invocation:{ id:'inv-fix' }, status:'landed', target:'main', commit:'abc1234567',
      workspace:'shared', changed:true, fresh_sessions:1 });
  });
  const oldConfirm = globalThis.confirm;
  globalThis.confirm = () => true;
  t.after(() => { if (oldConfirm) globalThis.confirm = oldConfirm; else delete globalThis.confirm; });
  const root = mount(t);
  render(html`<${WorkspacePanel} s=${S} />`, root);
  assert.match(root.text, /Isolated worktrees.*target main.*src\/app\.js.*\+4 −1.*assets\/logo\.png.*binary/s);
  assert.match(root.text, /@dev.*\+2.*−1.*zori\/run\/dev/s);
  assert.match(root.text, /Integration problems.*since inv-9.*fix attempts 1.*Manual resolution/s);
  await root.click('Retry fix');
  assert.deepEqual(calls[0], ['/api/runs/team%2F1/crew/conflicts/dev/retry', {}]);
  await root.click('Discard + archive');
  assert.deepEqual(calls[1], ['/api/runs/team%2F1/crew/conflicts/dev/discard', {}]);
  set({ crewTrunk: { ...S.crewTrunk, integration_blockers:{} } });
  render(html`<${WorkspacePanel} s=${S} />`, root);
  await root.click('Land trunk');
  assert.deepEqual(calls[2], ['/api/runs/team%2F1/crew/land', { mode:'squash' }]);

  set({ crewWorkspace: { ...S.crewWorkspace, workspace:'shared' }, crewTrunk: null });
  render(html`<${WorkspacePanel} s=${S} />`, root);
  await root.click('Switch to worktree');
  assert.deepEqual(calls[3], ['/api/runs/team%2F1/crew/workspace', { workspace:'worktree', abandon_trunk:false }]);
});

test('crew card shows a compact worktree chip, never the raw member path', async t => {
  t.after(() => set({ crewTrunk: null }));
  start();
  const frame = snapshot(1, 0);
  await applySnapshot(runId, frame);
  const node = { ...members[0], task: members[0], status: 'done', resumable: false, questions: [] };
  const trunkMember = over => ({ id: 'dev', branch: 'zori/team/1/dev', path: '/runs/team/1/worktrees/dev',
    exists: true, ahead: 0, behind: 0, ...over });
  set({ crewTrunk: { members: [trunkMember({ ahead: 2, behind: 1 }),
    { id: 'qa_1', branch: 'zori/team/1/qa_1', path: '/runs/team/1/worktrees/qa_1', exists: false, ahead: 0, behind: 0 }] } });
  const root = mount(t);
  const chip = () => root.all().find(n => (n.attrs.class || '').split(' ').includes('crew-ws'));
  render(html`<${Card} n=${node} />`, root);
  assert.equal(chip().text.trim(), '⎇ +2 −1');
  assert.match(chip().attrs.title, /zori\/team\/1\/dev · 2 ahead, 1 behind/);
  assert.ok(!root.text.includes('zori/team/1/dev'), 'raw member path must not render on the card');
  assert.ok(!root.text.includes('/runs/team/1/worktrees'), 'raw worktree cwd must not render on the card');
  set({ crewTrunk: { members: [trunkMember({}), trunkMember({ id: 'qa_1', exists: false })] } });
  render(html`<${Card} n=${node} />`, root);
  assert.equal(chip().text.trim(), '⎇');
  assert.ok((chip().attrs.class || '').includes('synced'));
  set({ crewTrunk: { members: [trunkMember({})] },
    snap: { ...S.snap, crew: { ...S.snap.crew, integration_blockers: { dev: { status: 'conflict' } } } } });
  render(html`<${Card} n=${node} />`, root);
  assert.ok((chip().attrs.class || '').includes('conflict'));
  assert.equal(chip().text.trim(), '⎇ !');
});

test('crew card shows a rate-limit badge only while the window is open', async t => {
  start();
  await applySnapshot(runId, snapshot(1, 0));
  const node = { ...members[0], task: members[0], status: 'queued', resumable: false, questions: [] };
  const root = mount(t);
  const limit = () => root.all().find(n => (n.attrs.class || '').split(' ').includes('card-limit'));
  render(html`<${Card} n=${node} />`, root);
  assert.equal(limit(), undefined, 'no badge without a mark');
  const until = Math.floor(Date.now() / 1000) + 1900;
  render(html`<${Card} n=${{ ...node, rate_limited_until: until }} />`, root);
  assert.ok(limit(), 'active limit shows the badge');
  assert.match(limit().text, /\d+m/);
  assert.match(limit().attrs.title, /Rate limited/);
  render(html`<${Card} n=${{ ...node, rate_limited_until: Math.floor(Date.now() / 1000) - 5 }} />`, root);
  assert.equal(limit(), undefined, 'expired limit hides the badge');
});

// Minimal DOM adapter for the bundled Preact renderer. No external test
// dependencies or backend are required to exercise hooks and tab switches.
class Element {
  constructor(localName, data) {
    Object.assign(this, { localName, data, childNodes: [], events: {}, style: {}, attrs: {}, onclick: null });
  }
  get firstChild() { return this.childNodes[0]; }
  get nextSibling() { const a = this.parentNode?.childNodes; return a?.[a.indexOf(this) + 1]; }
  get text() { return this.data ?? this.innerHTML ?? this.childNodes.map(c => c.text).join(''); }
  appendChild(node) { this.insertBefore(node, null); }
  insertBefore(node, next) {
    node.parentNode?.removeChild(node);
    this.childNodes.splice(next ? this.childNodes.indexOf(next) : this.childNodes.length, 0, node);
    node.parentNode = this;
  }
  removeChild(node) { this.childNodes.splice(this.childNodes.indexOf(node), 1); node.parentNode = null; }
  setAttribute(k,v) { this.attrs[k] = v; }
  removeAttribute(k) { delete this.attrs[k]; }
  addEventListener(k,fn) { this.events[k] = fn; }
  removeEventListener(k) { delete this.events[k]; }
  showModal() {}
  close() {}
  all() { return [this, ...this.childNodes.flatMap(n => n.all())]; }
  async click(label) {
    const node = this.all().find(el => el.localName === 'button' && (el.text.includes(label) || el.attrs['aria-label'] === label));
    assert.ok(node, 'Missing button ' + label);
    node.events.click.call(node, { type:'click', stopPropagation() {} });
    await delay(0);
  }
}
function mount(t) {
  const root = new Element('main');
  globalThis.document = { createElement: tag => new Element(tag), createElementNS: (_,tag) => new Element(tag),
    createTextNode: data => new Element(null, String(data)) };
  t.after(() => { render(null, root); delete globalThis.document; });
  return root;
}

for (const phone of [false,true]) test('render attempt, transcript channels and file previews · ' + (phone ? 'phone' : 'desktop'), async t => {
  start();
  await applySnapshot(runId, snapshot(1, 0));
  const root = mount(t);
  const artifacts = ['output.md','changes.diff'].map((name,k) => ({id:'art-' + k, member:'dev', attempt_nonce:'r0', name}));
  const invocation = { id:'inv-1', member:'dev', attempt_nonce:'r0', status:'done' };
  S.crewCursor.invocations = [invocation];
  const urls = [];
  t.mock.method(globalThis, 'fetch', async url => {
    urls.push(url);
    if (url.endsWith('/art-1')) return new Response('@@ hunk\n-old\n+new');
    if (url.endsWith('/art-0')) return new Response('**report**');
    return response({ attempt:'r0', invocation, turns:[{role:'agent', text:'Selected attempt'}],
      tool_calls:[{title:'Read source',exit_code:0,output:'Tool output'}], thoughts:[{text:'Reasoning'}],
      prompt:'Saved prompt',output:'Final answer',artifacts });
  });
  openAttempt('dev', 'inv-1', 'r0');
  render(html`<${NodePanel} s=${S} phone=${phone} />`, root);
  await until(() => root.text.includes('Selected attempt'));
  assert.deepEqual(urls, ['/api/runs/team%2F1/nodes/dev/details?attempt=r0']);
  assert.match(root.text, /Tool calls.*Read source.*exit 0.*Tool output.*Thoughts.*Reasoning/s);
  await root.click('Output');
  assert.match(root.text, /Saved prompt.*Final answer/s);
  await root.click('Artifacts');
  await root.click('changes.diff');
  await until(() => root.text.includes('+new'));
  assert.ok(root.all().some(n => n.attrs.class === 'plus'));
  await root.click('Close');
  await root.click('output.md');
  await until(() => root.text.includes('<strong>report</strong>'));
  assert.ok(root.all().some(n => n.attrs.href?.endsWith('art-0?download=1')));
});

test('phone Chat, Team, Files, keyboard, stateless card and ASK inbox', async t => {
  start();
  const frame = snapshot(1, 0);
  frame.nodes.dev.questions.push({id:42,text:'Proceed?',options:['Yes']});
  frame.crew.auto_paused = true;
  await applySnapshot(runId, frame);
  assert.equal(openQuestionCount(), 1);
  const root = mount(t);
  render(html`<${TeamChat} s=${S} phone />`, root);
  assert.match(root.text, /Resume.*PAUSED.*ChatTeam \(2\)Files.*Proceed\?/s);
  assert.ok(root.all().some(n => n.attrs['aria-label'] === 'Message to team'));
  set({ crewTab:'Team' });
  render(html`<${TeamChat} s=${S} phone />`, root);
  assert.match(root.text, /@dev.*Backend.*stateless/s);
  render(html`<${Card} n=${{...members[0],task:members[0],status:'pending',resumable:false}} />`,root);
  assert.ok(!root.all().some(n => n.attrs.class?.startsWith('port')));
  assert.match(root.text, /idle.*stateless/s);
  assert.match(readFileSync(new URL('./phone.js',import.meta.url),'utf8'), /closest.*\.crew-compose.*\.ask-reply/);
  assert.match(readFileSync(new URL('./styles.css',import.meta.url),'utf8'), /\.phone\.kb-open \.crew-chat/);
});

test('Team Chat ASK card uses inline layout, accessible Reply capsule, shared busy lock and error draft retention', async t => {
  start();
  const frame = snapshot(1, 0);
  frame.nodes.dev.questions.push({ id: 7, text: 'Ship now?', options: ['Ship', 'Hold'] });
  await applySnapshot(runId, frame);
  const root = mount(t);
  let failOnce = true;
  const sent = [];
  t.mock.method(globalThis, 'fetch', async (url, init) => {
    if (url.endsWith('/answer')) {
      sent.push(JSON.parse(init.body));
      if (failOnce) { failOnce = false; return new Response('busy', { status: 500 }); }
      return response({ ok: true });
    }
    return response({ items: [], next_after_seq: 0 });
  });
  render(html`<${TeamChat} s=${S} />`, root);
  const card = root.all().find(n => (n.attrs.class || '').includes('ask-card'));
  assert.ok(card, 'renders .ask-card');
  assert.ok((card.attrs.class || '').includes('ask-inline'), 'Team Chat ASK uses .ask-inline');
  assert.ok(!(card.attrs.class || '').includes('ask-pin'), 'Team Chat ASK omits pinned height-cap class');
  const ta = root.all().find(n => n.attrs['aria-label'] === 'Answer to dev');
  const sendBtn = root.all().find(n => n.attrs['aria-label'] === 'Send answer');
  assert.ok(ta && sendBtn, 'Reply exposes Answer to <name> and Send answer');
  assert.ok('disabled' in sendBtn.attrs, 'blank answer disables Send answer');
  // Type multiline draft
  ta.events.Input.call(ta, { type: 'Input', target: { value: 'Go ahead\nline 2' } });
  await delay(0);
  assert.ok(!('disabled' in root.all().find(n => n.attrs['aria-label'] === 'Send answer').attrs));
  // IME composition ignores Ctrl+Enter
  ta.events.KeyDown.call(ta, { type: 'KeyDown', key: 'Enter', ctrlKey: true, isComposing: true, preventDefault() {}, stopPropagation() {} });
  assert.equal(sent.length, 0, 'IME composition must not submit');
  // Failed submit preserves draft
  await root.click('Send answer');
  await until(() => sent.length === 1);
  assert.equal(sent[0].text, 'Go ahead\nline 2');
  assert.equal(root.all().find(n => n.attrs['aria-label'] === 'Answer to dev').attrs.value, 'Go ahead\nline 2', 'failed submit preserves draft');
  // Retry succeeds and clears draft
  await root.click('Send answer');
  await until(() => sent.length === 2);
  assert.equal(root.all().find(n => n.attrs['aria-label'] === 'Answer to dev').attrs.value, '');
});

test('create a team from drafts and open its compact event stream without launching a DAG', async t => {
  newCrew();
  set({ flow: { ...S.flow, name: ' backend ', cwd: '/tmp/project' } });
  await saveMember({ id:'dev', harness:'echo', role:'Developer', read_only:true });
  let body, stream, posted;
  t.mock.method(globalThis, 'fetch', async (url, init) => {
    if (init) { posted = url; body = JSON.parse(init.body); return response({ run_id:runId, kind:'crew' }); }
    if (url === '/api/runs') return response([{run_id:runId,kind:'crew'}]);
    assert.equal(url, '/api/runs/team%2F1/flow');
    return response({ mode:'crew', ...body });
  });
  const old = globalThis.EventSource;
  globalThis.EventSource = class {
    constructor(url) { stream = url; }
    addEventListener(event) { assert.equal(event, 'run'); }
    close() {}
  };
  globalThis.requestAnimationFrame = () => {};
  t.after(() => {
    newCanvas();
    delete globalThis.requestAnimationFrame;
    if (old) globalThis.EventSource = old;
    else delete globalThis.EventSource;
  });
  await createCrew();
  assert.equal(posted, '/api/crews');
  assert.equal(body.name, 'backend');
  assert.equal(body.crew.max_parallel, 2);
  assert.equal(body.max_parallel, 2);
  assert.deepEqual(body.tasks, [{ id:'dev', role:'Developer', harness:'echo', in:'', read_only:true, pos:{x:0,y:0} }]);
  assert.equal(stream, '/api/runs/team%2F1/ui-events');
  assert.equal(S.flow.mode, 'crew');
});

test('Crew message links: route extraction, live dedup/expiry, history load, reconnect and preview focus', async t => {
  const memberIds = new Set(['dev', 'qa_1', 'designer']);
  // Route extraction rules
  assert.deepEqual(crewMessageRoute({ author: 'system', kind: 'system', to: ['dev'] }, memberIds), { pairs: [], members: [] });
  assert.deepEqual(crewMessageRoute({ author: 'user', kind: 'user', to: ['dev', 'qa_1', 'ghost'] }, memberIds), { pairs: [], members: ['dev', 'qa_1'] });
  assert.deepEqual(crewMessageRoute({ author: 'dev', kind: 'result', to: ['user'] }, memberIds), { pairs: [], members: ['dev'] });
  assert.deepEqual(crewMessageRoute({ author: 'dev', kind: 'ask', to: ['qa_1', 'designer', 'dev', 'ghost'], reply_to: 'm0' }, memberIds), {
    pairs: [
      { key: 'dev>qa_1', from: 'dev', to: 'qa_1' },
      { key: 'dev>designer', from: 'dev', to: 'designer' },
    ],
    members: ['dev', 'qa_1', 'designer'],
  });

  // Live pair dedup, timer refresh, opposite direction, reconnect staleness, expiry
  const t0 = 1_700_000_000_000;
  const s0 = Math.floor(t0 / 1000);
  let links = nextCrewLinks([], [{ id: 'm1', seq: 1, author: 'dev', to: ['qa_1'], created_at: s0 }], memberIds, { nowMs: t0 });
  assert.equal(links.length, 1);
  assert.equal(links[0].key, 'dev>qa_1');
  assert.equal(links[0].pulse, 1);
  assert.equal(links[0].expiresAt, t0 + CREW_LINK_TTL_MS);

  // Opposite reply keeps both directed pairs; repeat refreshes timer & bumps pulse
  links = nextCrewLinks(links, [
    { id: 'm2', seq: 2, author: 'qa_1', to: ['dev'], created_at: s0 + 1 },
    { id: 'm3', seq: 3, author: 'dev', to: ['qa_1'], created_at: s0 + 2 },
  ], memberIds, { nowMs: t0 + 2000 });
  assert.deepEqual(links.map(l => [l.key, l.pulse, l.expiresAt]).sort(), [
    ['dev>qa_1', 2, t0 + 2000 + CREW_LINK_TTL_MS],
    ['qa_1>dev', 1, t0 + 2000 + CREW_LINK_TTL_MS],
  ]);

  // After reconnect: messages older than 4s window are skipped, recent ones pass
  const afterPause = t0 + 30_000;
  const afterSec = Math.floor(afterPause / 1000);
  const reconnected = nextCrewLinks(links, [
    { id: 'm4', seq: 4, author: 'dev', to: ['designer'], created_at: afterSec - 12 },
    { id: 'm5', seq: 5, author: 'designer', to: ['dev'], created_at: afterSec - 1 },
  ], memberIds, { afterReconnect: true, nowMs: afterPause, refNowMs: afterPause });
  assert.deepEqual(reconnected.map(l => l.key), ['designer>dev']);
  assert.deepEqual(pruneCrewLinks(reconnected, afterPause + CREW_LINK_TTL_MS), []);

  // Integration with followCrew: initial history loads with zero live links;
  // new live seq triggers links; invocation-only version bump does not;
  // run switch clears links and preview.
  start();
  const nowSec = Math.floor(Date.now() / 1000);
  const msgLog = [
    { id: 'm1', seq: 1, kind: 'ask', author: 'dev', to: ['qa_1'], body: 'Old history', created_at: nowSec - 60 },
  ];
  t.mock.method(globalThis, 'fetch', async (url) => {
    if (url.includes('/messages')) {
      const after = Number(url.split('=').at(-1));
      const rows = msgLog.filter(m => m.seq > after);
      return response({ messages: rows, next_after_seq: msgLog.at(-1)?.seq || 0, artifacts: {} });
    }
    if (url.includes('/invocations')) return response({ invocations: [], next_after_seq: 0 });
    return response({ artifacts: [] });
  });

  await applySnapshot(runId, snapshot(1, 1, 0));
  await until(() => S.crewCursor?.msgSeq === 1 && S.crewCursor?.msgBootstrapped);
  assert.deepEqual(S.crewLinks, [], 'initial history must not replay live arrows');

  // New live message seq=2 triggers live arrow
  msgLog.push({ id: 'm2', seq: 2, kind: 'reply', author: 'qa_1', to: ['dev'], body: 'Looks good', created_at: nowSec });
  await applySnapshot(runId, snapshot(2, 2, 0));
  await until(() => S.crewCursor?.msgSeq === 2);
  assert.deepEqual(S.crewLinks.map(l => [l.from, l.to, l.pulse]), [['qa_1', 'dev', 1]]);

  // Invocation-only snapshot bump (same msgSeq=2) must NOT re-trigger
  await applySnapshot(runId, snapshot(3, 2, 0));
  await delay(10);
  assert.deepEqual(S.crewLinks.map(l => [l.from, l.to, l.pulse]), [['qa_1', 'dev', 1]]);

  // Reconnect with stale message (15s old) skips live arrow
  S.crewCursor.afterReconnect = true;
  msgLog.push({ id: 'm3', seq: 3, kind: 'ask', author: 'dev', to: ['qa_1'], body: 'Missed during disconnect', created_at: nowSec - 15 });
  await applySnapshot(runId, snapshot(4, 3, 0));
  await until(() => S.crewCursor?.msgSeq === 3);
  assert.deepEqual(S.crewLinks.map(l => l.key), ['qa_1>dev'], 'stale post-reconnect message skipped');

  // Desktop vs phone route focusability & preview state
  const root = mount(t);
  render(html`<${TeamChat} s=${S} />`, root);
  const desktopRoutes = root.all().filter(n => n.attrs.class === 'crew-route');
  assert.ok(desktopRoutes.length >= 3 && desktopRoutes.every(r => r.attrs.tabIndex === 0), 'desktop routes are keyboard focusable');
  previewCrewMessage('m1');
  assert.equal(S.crewPreviewMsg, 'm1');
  clearCrewPreview('m2');
  assert.equal(S.crewPreviewMsg, 'm1', 'mismatched clear preserves active preview');
  clearCrewPreview('m1');
  assert.equal(S.crewPreviewMsg, null);

  render(html`<${TeamChat} s=${S} phone />`, root);
  const phoneRoutes = root.all().filter(n => n.attrs.class === 'crew-route');
  assert.ok(phoneRoutes.every(r => r.attrs.tabIndex === undefined), 'phone routes remain plain text');

  // Switching run resets links and preview
  previewCrewMessage('m1');
  newCanvas();
  assert.deepEqual(S.crewLinks, []);
  assert.equal(S.crewPreviewMsg, null);
});

test('invocation growth reads the cursor before reconciling older work and late diff publication', async t => {
  start();
  const urls = [];
  const rows = [{ id:'inv-1', seq:1, member:'dev', status:'running' }];
  t.mock.method(globalThis, 'fetch', async url => {
    urls.push(url);
    const after = Number(url.split('=').at(-1));
    return response({ invocations: rows.filter(i => i.seq > after), next_after_seq:rows.length });
  });
  await applySnapshot(runId, snapshot(1,0,1));
  await until(() => S.crewCursor.invSeq === 1);
  rows[0].status = 'waiting-reply';
  rows[0].artifacts = ['out','patch'];
  rows.push({ id:'inv-2', seq:2, member:'qa_1', status:'running' });
  await applySnapshot(runId, snapshot(2,0,2));
  await until(() => S.crewCursor.invocations[0].status === 'waiting-reply');
  assert.deepEqual(urls.map(url => url.split('=').at(-1)), ['0','1','0']);
  const catalog = { out:{ kind:'output',name:'output.md' }, patch:{kind:'diff',name:'changes.diff'} };
  assert.deepEqual(messageFiles({ kind:'ask' }, catalog, rows[0]), [catalog.patch]);
});

test('Team Chat retries a failed invocation through the crew endpoint', async t => {
  start();
  await applySnapshot(runId, snapshot(1, 2));
  const failed = { id: 'inv-9', member: 'dev', status: 'failed', error: 'provider quota',
    chain_id: 'chain-1', trigger_message: 'msg-1', harness: 'bad', attempt_nonce: 'r0',
    queued_at: 1, started_at: 1, ended_at: 2 };
  S.crewCursor.invocations = [failed];
  S.crewCursor.artifacts = {};
  S.crewCursor.messages = [
    { id: 'msg-1', seq: 1, author: 'user', to: ['dev'], kind: 'user', body: 'do work',
      artifacts: [], invocation: null, chain_id: 'chain-1', created_at: 1 },
    { id: 'msg-2', seq: 2, author: 'dev', to: ['user'], kind: 'result',
      body: '(failed: provider quota)', artifacts: [], invocation: 'inv-9',
      chain_id: 'chain-1', created_at: 2, metrics: null, integration: null, reply_to: 'msg-1' },
  ];
  const calls = [];
  t.mock.method(globalThis, 'fetch', async (url, init) => {
    calls.push(url);
    return response({ invocation: { ...failed, id: 'inv-10', status: 'queued' } });
  });
  const root = mount(t);
  render(html`<${TeamChat} s=${S} />`, root);
  assert.ok(root.all().filter(n => n.localName === 'button' && n.text.includes('Retry')).length >= 1,
    'failed invocation offers a Retry action');
  await root.click('Retry');
  assert.ok(calls.includes('/api/runs/team%2F1/crew/invocations/inv-9/retry'), JSON.stringify(calls));
});
