// Opt-in browser + real-server Crew integration regression. Build first:
//   cargo build
// Run with:
//   ZORI_PLAYWRIGHT_MODULE=/tmp/tools/node_modules/playwright/index.mjs node web/crew.e2e.mjs
// ZORI_CHROME may override the locally installed Chrome executable.
// The server intentionally runs WITHOUT ZORI_WEB_DIR: this is also the
// embedded-static-asset verification for web/crew.js and the console shell.
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { resolve, join } from 'node:path';
import { spawn, execFileSync } from 'node:child_process';
import { once } from 'node:events';
import net from 'node:net';

const { chromium } = await import(process.env.ZORI_PLAYWRIGHT_MODULE || 'playwright');
const root = await mkdtemp(join(tmpdir(), 'zori-crew-e2e-'));
const home = join(root, 'home'), repo = join(root, 'repo'), stateDir = join(root, 'fake-state');
const runsRoot = join(root, 'runs'), flowsRoot = join(root, 'flows');
await Promise.all([join(home, '.zori'), repo, stateDir, runsRoot, flowsRoot].map(p => mkdir(p, { recursive: true })));
execFileSync('git', ['init', '-q'], { cwd: repo });
execFileSync('git', ['config', 'user.email', 'crew@example.com'], { cwd: repo });
execFileSync('git', ['config', 'user.name', 'Crew E2E'], { cwd: repo });
await writeFile(join(repo, 'app.txt'), 'base\n');
execFileSync('git', ['add', '.'], { cwd: repo });
execFileSync('git', ['commit', '-q', '-m', 'init'], { cwd: repo });

const bin = resolve(process.env.CARGO_TARGET_DIR || 'target', 'debug/zori');
const fixture = resolve('tests/fixtures/fake-crew-harness.sh');
const q = JSON.stringify;
const harnessBlock = (id, model) => `${id}:
  command: [${q(fixture)}]
  prompt_via: stdin
  transcript_chat: true
  model_flag: --model
  models_cmd: [/bin/echo, ${model}]
  env:
    FAKE_CREW_STATE: ${q(stateDir)}
    ZORI_BIN: ${q(bin)}
`;
await writeFile(join(home, '.zori/harnesses.yml'), harnessBlock('crew-alpha', 'alpha-mini') + harnessBlock('crew-beta', 'beta-mini'));
await writeFile(join(home, '.zori/fleet.json'), JSON.stringify({
  models: [
    { harness: 'crew-alpha', model: 'alpha-mini' },
    { harness: 'crew-beta', model: 'beta-mini' },
  ],
  huskies: [],
}));
await writeFile(join(home, '.zori/settings.json'), JSON.stringify({ default_cwd: repo }));

const sock = net.createServer(); sock.listen(0, '127.0.0.1'); await once(sock, 'listening');
const port = sock.address().port; await new Promise(r => sock.close(r));
const url = `http://127.0.0.1:${port}`;
const delay = ms => new Promise(r => setTimeout(r, ms));
let server, browser;
const serverLog = { stdout: '', stderr: '' };

async function start() {
  const env = { ...process.env, HOME: home, TMPDIR: join(root, 'tmp') };
  delete env.ZORI_WEB_DIR;
  await mkdir(join(root, 'tmp'), { recursive: true });
  server = spawn(bin, ['ui', '--no-auth', '--bind', `127.0.0.1:${port}`, '--runs-root', runsRoot, '--flows-root', flowsRoot], {
    cwd: root, env, stdio: ['ignore', 'pipe', 'pipe'],
  });
  server.stdout.on('data', d => { serverLog.stdout += d; });
  server.stderr.on('data', d => { serverLog.stderr += d; });
  for (let i = 0; i < 160; i++) {
    if (server.exitCode !== null) throw Error(`zori ui exited during startup (${server.exitCode})\n${serverLog.stderr}`);
    try { if ((await fetch(url + '/api/settings')).ok) return; } catch {}
    await delay(50);
  }
  throw Error('zori ui failed to start\n' + serverLog.stderr);
}
async function stop() {
  if (!server || server.exitCode !== null) return;
  const done = once(server, 'exit');
  server.kill('SIGTERM');
  const timeout = delay(10000).then(() => { throw Error('zori ui did not stop'); });
  await Promise.race([done, timeout]);
}
async function api(path, options = {}) {
  const r = await fetch(url + path, {
    ...options,
    headers: { 'content-type': 'application/json', ...(options.headers || {}) },
  });
  const text = await r.text();
  if (!r.ok) throw Error(`${options.method || 'GET'} ${path}: ${r.status} ${text}`);
  return text ? JSON.parse(text) : null;
}
async function waitApi(label, fn, timeout = 12000) {
  const started = Date.now();
  let last;
  while (Date.now() - started < timeout) {
    try {
      const value = await fn();
      if (value) return value;
    } catch (e) { last = e; }
    await delay(80);
  }
  throw Error(`timed out waiting for ${label}${last ? ` — ${last.message}` : ''}`);
}
async function crewMessages(runId) {
  return (await api(`/api/runs/${encodeURIComponent(runId)}/crew/messages`)).messages;
}
async function crewInvocations(runId) {
  return (await api(`/api/runs/${encodeURIComponent(runId)}/crew/invocations`)).invocations;
}
async function waitMessage(page, runId, needle, timeout = 12000) {
  const msg = await waitApi(`message ${needle}`, async () =>
    (await crewMessages(runId)).find(m => (m.body || '').includes(needle)), timeout);
  await page.getByText(needle, { exact: false }).first().waitFor({ timeout: 5000 });
  return msg;
}
async function chooseRecipient(page, id) {
  const compose = page.locator('.crew-compose');
  if (await compose.getByRole('button', { name: `Remove @${id}`, exact: true }).count()) return;
  await compose.getByRole('button', { name: 'Choose recipients', exact: true }).click();
  const drawer = page.locator('dialog[open]');
  await drawer.getByRole('button', { name: new RegExp(`@${id}\\b`) }).click();
  await drawer.getByRole('button', { name: 'Done', exact: true }).click();
  await compose.getByRole('button', { name: `Remove @${id}`, exact: true }).waitFor();
}
async function sendToMember(page, id, body) {
  await chooseRecipient(page, id);
  const input = page.getByLabel('Message to team');
  await input.fill(body);
  await page.getByRole('button', { name: 'Send team message', exact: true }).click();
}
async function sendWithAutocomplete(page, id, body) {
  const input = page.getByLabel('Message to team');
  await input.pressSequentially('@' + id.slice(0, 4), { delay: 5 });
  await page.locator('.crew-menu button', { hasText: '@' + id }).first().click();
  await input.fill(body);
  await page.getByRole('button', { name: 'Send team message', exact: true }).click();
  await page.locator('.crew-compose').getByRole('button', { name: `Remove @${id}`, exact: true }).waitFor();
}
async function addDesktopMember(page, spec) {
  await page.locator('.d-tools').getByRole('button', { name: 'Add member', exact: true }).click();
  const picker = page.locator('.picker.quick');
  await picker.waitFor();
  await picker.getByRole('button', { name: `${spec.harness} · ${spec.model}`, exact: true }).click();
  const drawer = page.locator('.crew-modal');
  await drawer.waitFor();
  await drawer.getByLabel('Name').fill(spec.name);
  await drawer.getByLabel('Role').fill(spec.role);
  await drawer.locator('textarea[aria-label="Task"]').fill(spec.instructions);
  await drawer.getByLabel('Harness').selectOption(spec.harness);
  await drawer.getByLabel('Model').fill(spec.model);
  if (spec.readOnly) await drawer.locator('input[type="checkbox"]').first().check();
  await drawer.locator('.zb-tools').getByRole('button', { name: 'Add member', exact: true }).click();
  await drawer.waitFor({ state: 'detached' });
  await page.locator('.canvas .card', { hasText: spec.name }).waitFor();
}
async function visibleText(page, needle) {
  return page.getByText(needle, { exact: false }).first().isVisible().catch(() => false);
}
function recordStep(evidence, key, pass, detail = '') {
  evidence.mvp[key] = { status: pass ? 'pass' : 'fail', detail };
  assert.equal(pass, true, `${key}: ${detail}`);
}

const evidence = { root, viewport: { desktop: [1280, 860], phone: [390, 844] }, embedded: {}, mvp: {}, messages: [], artifacts: [], browserErrors: [] };
try {
  await start();
  for (const path of ['/', '/web/app.js', '/web/crew.js', '/web/styles.css']) {
    const r = await fetch(url + path);
    evidence.embedded[path] = { status: r.status, bytes: (await r.arrayBuffer()).byteLength, zoriWebDir: false };
    assert.equal(r.status, 200, `embedded asset ${path}`);
    assert.ok(evidence.embedded[path].bytes > 100, `embedded asset ${path} is non-empty`);
  }

  browser = await chromium.launch({ executablePath: process.env.ZORI_CHROME, headless: true });
  const page = await browser.newPage({ viewport: { width: 1280, height: 860 } });
  page.on('dialog', d => d.accept().catch(() => {}));
  page.on('pageerror', e => evidence.browserErrors.push(`desktop pageerror: ${e.message}`));
  page.on('console', msg => {
    if (msg.type() === 'error' && !/net::ERR|Failed to load resource/.test(msg.text())) evidence.browserErrors.push(`desktop console: ${msg.text()}`);
  });
  await page.goto(url);
  await page.getByRole('button', { name: 'New Crew', exact: true }).waitFor();

  // 1–2. Build a three-specialist crew on the desktop canvas: two harnesses,
  // explicit roles/instructions and one read-only member. Crew cards must not
  // gain DAG ports or edges.
  await page.getByRole('button', { name: 'New Crew', exact: true }).click();
  await addDesktopMember(page, { name: 'architect', role: 'System architect', harness: 'crew-alpha', model: 'alpha-mini', instructions: 'Design the integration proof and consult dev when evidence is ready.' });
  await addDesktopMember(page, { name: 'dev', role: 'Backend reviewer', harness: 'crew-beta', model: 'beta-mini', instructions: 'Review plans, diffs and artifact evidence precisely.' });
  await addDesktopMember(page, { name: 'qa', role: 'QA validator', harness: 'crew-alpha', model: 'alpha-mini', instructions: 'Validate handoffs and report compactly.', readOnly: true });
  assert.equal(await page.locator('.canvas .card').count(), 3);
  assert.equal(await page.locator('.canvas svg.edges').count(), 0, 'Crew canvas must not render DAG edges');
  assert.equal(await page.locator('.canvas .port').count(), 0, 'Crew cards must not render DAG ports');
  recordStep(evidence, '1_multi_member_harnesses_roles', true, 'architect/qa on crew-alpha, dev on crew-beta; distinct roles; qa read-only');

  const config = page.locator('.crew-config');
  await config.getByLabel('Team name').fill('integration-crew');
  await config.getByLabel('Working directory').fill(repo);
  assert.equal(await config.getByLabel('Workspace isolation').inputValue(), 'auto');
  await config.getByLabel('Workspace isolation').selectOption('shared');
  assert.equal(await config.getByLabel('Max parallel').inputValue(), '2');
  await config.getByRole('button', { name: 'Create Crew', exact: true }).click();
  const runId = await waitApi('created crew run', async () => {
    const runs = await api('/api/runs');
    return runs.find(r => r.kind === 'crew' && r.flow_name === 'integration-crew')?.run_id;
  });
  evidence.runId = runId;
  await page.locator('.crew-auto').waitFor();
  const flow = await api(`/api/runs/${encodeURIComponent(runId)}/flow`);
  assert.deepEqual(flow.tasks.map(t => [t.id, t.harness, t.model, t.role, !!t.read_only]), [
    ['architect', 'crew-alpha', 'alpha-mini', 'System architect', false],
    ['dev', 'crew-beta', 'beta-mini', 'Backend reviewer', false],
    ['qa', 'crew-alpha', 'alpha-mini', 'QA validator', true],
  ]);

  // Canvas configuration is live: drag a member, edit another member's role,
  // and later remove QA once its handoff evidence is complete.
  const qaBefore = flow.tasks.find(t => t.id === 'qa')?.pos || { x: 0, y: 0 };
  const qaCard = page.locator('.canvas .card', { hasText: '@qa' }).first();
  const qaBox = await qaCard.boundingBox();
  assert.ok(qaBox, 'qa card has a desktop canvas box');
  await page.mouse.move(qaBox.x + qaBox.width / 2, qaBox.y + qaBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(qaBox.x + qaBox.width / 2 + 96, qaBox.y + qaBox.height / 2 + 48, { steps: 8 });
  await page.mouse.up();
  await waitApi('qa canvas position patch', async () => {
    const cur = (await api(`/api/runs/${encodeURIComponent(runId)}/flow`)).tasks.find(t => t.id === 'qa')?.pos;
    return cur && Math.abs((cur.x || 0) - (qaBefore.x || 0)) > 20 && cur;
  });
  const devCard = page.locator('.canvas .card', { hasText: '@dev' }).first();
  await devCard.locator('button[aria-label^="Settings for dev"]').click();
  const memberEditor = page.locator('.crew-inspector');
  await memberEditor.waitFor();
  await memberEditor.getByLabel('Role').fill('Backend reviewer and artifact auditor');
  await memberEditor.getByRole('button', { name: 'Save changes', exact: true }).click();
  await waitApi('dev role update', async () =>
    (await api(`/api/runs/${encodeURIComponent(runId)}/flow`)).tasks.find(t => t.id === 'dev' && t.role === 'Backend reviewer and artifact auditor'));
  await memberEditor.getByRole('button', { name: '← Team Chat', exact: true }).click();

  // 3–7. Send to one member. The fake architect publishes a plan, edits the
  // shared Git worktree and consults dev; dev reads the explicit artifact,
  // output.md and changes.diff before replying with its own artifact.
  await sendWithAutocomplete(page, 'architect', 'START-MVP: design the integration proof');
  recordStep(evidence, '3_message_to_one_member', true, '@-autocomplete produced the explicit @architect recipient chip');
  const final = await waitMessage(page, runId, 'ARCHITECT-FINAL: received DEV-REPLY', 15000);
  assert.ok(final.artifacts?.length >= 1, 'final result has output/diff artifact references');
  await page.locator('.crew-message', { hasText: 'architect-plan.md' }).first().waitFor();
  await page.locator('.crew-message', { hasText: 'changes.diff' }).first().waitFor();
  await page.locator('.crew-message', { hasText: 'dev-review.md' }).first().waitFor();
  recordStep(evidence, '4_short_reply_with_artifacts', true, 'plan, dev review and changes.diff chips rendered');
  const askMsg = (await crewMessages(runId)).find(m => m.kind === 'ask' && m.author === 'architect');
  const replyMsg = (await crewMessages(runId)).find(m => m.kind === 'reply' && m.author === 'dev');
  assert.ok(askMsg?.to?.includes('dev'));
  assert.match(replyMsg.body, /artifacts=3 diff=yes output=yes/);
  const askRow = page.locator('.crew-message', { hasText: 'ask → @dev' }).first();
  await askRow.scrollIntoViewIfNeeded();
  await askRow.hover();
  await page.locator('.crew-links .crew-link-g.is-preview[data-from="architect"][data-to="dev"]').waitFor();
  assert.equal(await page.locator('.crew-card.crew-linked').count(), 2, 'preview outlines both route participants');
  await page.mouse.move(4, 4);
  await page.locator('.crew-links .crew-link-g.is-preview').waitFor({ state: 'detached' });
  recordStep(evidence, '6_agent_consults_colleague', true, `${askMsg.id}: architect --ask dev`);
  recordStep(evidence, '7_second_agent_received_first_artifacts', true, replyMsg.body);

  // 5. A direct continuation must see rolling prior context in the stateless
  // harness; 8. a handoff to QA exercises further autonomous interaction.
  const replySource = page.locator('.crew-message', { hasText: 'ARCHITECT-FINAL: received DEV-REPLY' }).last();
  await replySource.scrollIntoViewIfNeeded();
  await replySource.getByRole('button', { name: 'Reply', exact: true }).click();
  await page.locator('.crew-compose .crew-quote').waitFor();
  await page.getByLabel('Message to team').fill('CONTINUE-CONTEXT: continue with the previous design context');
  await page.getByRole('button', { name: 'Send team message', exact: true }).click();
  await waitMessage(page, runId, 'CONTEXT-CONTINUED: prior final visible');
  recordStep(evidence, '5_continuation_with_context', true, 'Reply composer quote; rolling own history reached the next fresh prompt');
  await page.locator('.canvas .card', { hasText: '@dev' }).first()
    .locator('button[aria-label="Address @dev"]').click();
  await page.locator('.crew-compose').getByRole('button', { name: 'Remove @dev', exact: true }).waitFor();
  await page.locator('.crew-compose').getByRole('button', { name: 'Remove @dev', exact: true }).click();
  await page.locator('.crew-compose').getByRole('button', { name: 'Remove @dev', exact: true }).waitFor({ state: 'detached' });
  await sendToMember(page, 'architect', 'HANDOFF-QA: hand off final validation to QA');
  const qaResult = await waitMessage(page, runId, 'QA-VALIDATION: handoff artifacts=3');
  assert.equal(qaResult.author, 'qa');
  recordStep(evidence, '8_further_interaction', true, 'architect handed off to QA; QA received three artifacts');

  await page.locator('.canvas .card', { hasText: '@qa' }).first()
    .locator('button[aria-label^="Settings for qa"]').click();
  await memberEditor.waitFor();
  await memberEditor.getByRole('button', { name: 'Remove', exact: true }).click();
  await waitApi('qa member removal', async () => {
    const tasks = (await api(`/api/runs/${encodeURIComponent(runId)}/flow`)).tasks;
    return tasks.length === 2 && !tasks.some(t => t.id === 'qa') && tasks;
  });
  await page.locator('.crew-chat').waitFor();
  recordStep(evidence, '2_canvas_setup', true, 'added three cards; moved QA; edited dev role; removed QA after its handoff; no ports/edges');

  // 9. Open the architect attempt through Team Chat Details, inspect prompt,
  // output and the real changes.diff preview in the member inspector.
  const resultRow = page.locator('.crew-message', { hasText: 'ARCHITECT-FINAL: received DEV-REPLY' })
    .filter({ has: page.getByRole('button', { name: 'Details', exact: true }) }).last();
  await resultRow.scrollIntoViewIfNeeded();
  await resultRow.getByRole('button', { name: 'Details', exact: true }).click();
  const inspector = page.locator('.crew-inspector');
  await inspector.waitFor();
  await inspector.locator('select.crew-attempt').waitFor();
  await inspector.getByRole('button', { name: 'Output', exact: true }).click();
  await inspector.getByText('ARCHITECT-FINAL: received DEV-REPLY', { exact: false }).waitFor();
  await inspector.getByRole('button', { name: 'Artifacts', exact: true }).click();
  await inspector.getByRole('button', { name: /changes\.diff/ }).first().click();
  const diffText = await page.locator('dialog[open] .crew-diff').innerText();
  assert.match(diffText, /ARCHITECT-FINAL-EDIT/);
  await page.locator('dialog[open]').getByRole('button', { name: 'Close', exact: true }).click();
  await inspector.getByRole('button', { name: '← Team Chat', exact: true }).click();
  recordStep(evidence, '9_invocation_details', true, 'attempt selector, output.md and changes.diff preview opened');

  // 10a. Operator intervention: answer the agent's ASK from Team Chat; the
  // stateless harness must receive the answer in its fresh continuation prompt.
  await sendToMember(page, 'architect', 'NEED-OPERATOR: ask whether to use safe fixture path');
  const question = page.locator('.crew-question').last();
  await question.getByText('Should I use the safe fixture path?', { exact: false }).waitFor();
  const askCard = question.locator('.ask-card.ask-inline');
  assert.equal(await askCard.evaluate((el) => el.scrollHeight <= el.clientHeight + 1 && getComputedStyle(el).overflowY === 'visible'), true, 'Crew ASK card must not clip');
  const answerInput = question.getByRole('textbox', { name: 'Answer to architect', exact: true });
  const answerSend = question.getByRole('button', { name: 'Send answer', exact: true });
  assert.equal(await answerSend.isDisabled(), true, 'blank answer keeps Send answer disabled');
  await answerInput.fill('operator-approved-42');
  await answerSend.click();
  await waitMessage(page, runId, 'OPERATOR-ANSWER-CONTINUED: operator-approved-42');

  // 10b. Pause/resume auto-communication, stop one invocation without stopping
  // its chain, then stop a second live chain explicitly.
  await page.getByRole('button', { name: 'Pause auto', exact: true }).click();
  await page.locator('.crew-auto.paused').waitFor();
  assert.equal((await api(`/api/runs/${encodeURIComponent(runId)}/crew/state`)).auto_paused, true);
  await page.getByRole('button', { name: 'Resume', exact: true }).click();
  await page.locator('.crew-auto:not(.paused)').waitFor();
  assert.equal((await api(`/api/runs/${encodeURIComponent(runId)}/crew/state`)).auto_paused, false);

  await sendToMember(page, 'architect', 'LONG-STOP: hold one invocation open');
  await waitApi('single-stop invocation running', async () => {
    const inv = (await crewInvocations(runId)).at(-1);
    return inv?.member === 'architect' && inv.status === 'running' && inv;
  });
  await page.locator('.crew-working').getByRole('button', { name: 'Stop', exact: true }).first().click();
  const stoppedInvocation = await waitApi('single invocation stopped', async () => {
    const inv = (await crewInvocations(runId)).at(-1);
    return inv?.member === 'architect' && ['stopped', 'cancelled', 'failed'].includes(inv.status) && inv;
  });
  assert.ok(stoppedInvocation.chain_id);

  await sendToMember(page, 'architect', 'LONG-STOP: hold the chain open');
  await waitApi('chain-stop invocation running', async () => {
    const inv = (await crewInvocations(runId)).at(-1);
    return inv?.member === 'architect' && inv.status === 'running' && inv;
  });
  await page.locator('.crew-working').getByRole('button', { name: 'Stop chain', exact: true }).click();
  const stopped = await waitApi('chain stopped', async () => {
    const invs = await crewInvocations(runId);
    const inv = invs.filter(i => i.member === 'architect').at(-1);
    return ['stopped', 'cancelled', 'failed'].includes(inv?.status) && inv;
  });
  assert.ok(stopped.chain_id);
  recordStep(evidence, '10_operator_intervention_stop_chain', true, `answered ASK; Pause/Resume; stopped invocation ${stoppedInvocation.id} and chain ${stopped.chain_id}/${stopped.id}`);

  await sendToMember(page, 'architect', 'LONG-STOP: keep unfinished across restart');
  await waitApi('pre-restart live invocation', async () => {
    const inv = (await crewInvocations(runId)).at(-1);
    return inv?.member === 'architect' && inv.status === 'running' && inv;
  });
  await stop();
  await start();
  await page.goto(`${url}/#run=${encodeURIComponent(runId)}`);
  await page.locator('.crew-auto.paused').waitFor({ timeout: 10000 });
  assert.equal((await api(`/api/runs/${encodeURIComponent(runId)}/crew/state`)).auto_paused, true);
  await page.getByText('автокоммуникация поставлена на паузу', { exact: false }).waitFor();
  await page.getByRole('button', { name: 'Resume', exact: true }).click();
  await page.locator('.crew-auto:not(.paused)').waitFor();
  await sendToMember(page, 'architect', 'AFTER-RESTART: continue with the saved team and history');
  await waitMessage(page, runId, 'RESTART-CONTINUED: saved team history visible');
  recordStep(evidence, '11_restart_preserves_crew_history_autopause', true, 'server restarted; PAUSED banner/system message; Resume; continuation saw saved history');

  // 12. P3 worktree UI on a second Crew in the same git repository. The API
  // deliberately omits crew.workspace: because cwd is a git checkout, the new
  // default must become worktree. A parallel same-file write produces a real
  // conflict, the automatic fix resolves it, chips/branch state render, and
  // the operator lands the trunk from the dialog.
  const wtCreated = await api('/api/crews', { method: 'POST', body: JSON.stringify({
    name: 'worktree-ui-crew', cwd: repo, permission_mode: 'bypass', max_parallel: 2,
    crew: { max_parallel: 2, max_autonomous_hops: 12, max_ask_depth: 6, max_queue_per_member: 32,
      history_window: 5, skill: true, integration: { fix_attempts: 1 } },
    tasks: [
      { id: 'architect', role: 'Worktree writer A', harness: 'crew-alpha', model: 'alpha-mini', in: '' },
      { id: 'dev', role: 'Worktree writer B', harness: 'crew-beta', model: 'beta-mini', in: '' },
    ],
  }) });
  const wtRun = wtCreated.run_id;
  const wtFlow = await api(`/api/runs/${encodeURIComponent(wtRun)}/flow`);
  assert.equal(wtFlow.crew?.workspace, 'worktree', 'new git Crew must default to worktree mode');
  await page.goto(`${url}/#run=${encodeURIComponent(wtRun)}`);
  await page.reload(); // hash-only navigation does not by itself reopen a run in the SPA
  await page.locator('.crew-auto').waitFor({ timeout: 10000 });
  await api(`/api/runs/${encodeURIComponent(wtRun)}/crew/messages`, { method: 'POST', body: JSON.stringify({
    to: ['architect', 'dev'], body: 'PARALLEL-CONFLICT: both write conflict.txt now',
  }) });
  const fixInv = await waitApi('automatic integration fix completion', async () =>
    (await crewInvocations(wtRun)).find(i => i.trigger === 'integration-fix' && i.status === 'done' && i.integration?.status === 'integrated'), 20000);
  await page.locator('.crew-integration.conflict').first().waitFor({ timeout: 10000 });
  await page.locator('.crew-integration.integrated').first().waitFor({ timeout: 10000 });
  await page.locator('.crew-message', { hasText: 'INTEGRATION-FIXED-BY-' }).first().waitFor();
  await page.locator('.canvas .crew-branch').first().waitFor({ timeout: 10000 });
  const trunkBefore = await api(`/api/runs/${encodeURIComponent(wtRun)}/crew/trunk`);
  assert.ok(trunkBefore.diffstat.some(line => line.endsWith('\tconflict.txt')), `trunk diffstat: ${trunkBefore.diffstat}`);
  assert.equal(trunkBefore.members.length, 2);
  assert.ok(trunkBefore.members.every(m => typeof m.ahead === 'number' && typeof m.behind === 'number'));

  await page.getByRole('button', { name: 'Trunk', exact: true }).click();
  const trunkDrawer = page.locator('dialog[open]', { hasText: 'Workspace and trunk' });
  await trunkDrawer.getByText('conflict.txt', { exact: false }).waitFor();
  await trunkDrawer.getByText('Member branches', { exact: true }).waitFor();
  await trunkDrawer.getByLabel('Land message').fill('e2e worktree crew land');
  await trunkDrawer.getByRole('button', { name: 'Land trunk', exact: true }).click();
  await trunkDrawer.getByText(/Landed on|already up to date/, { exact: false }).waitFor({ timeout: 10000 });
  const landedConflict = await readFile(join(repo, 'conflict.txt'), 'utf8');
  assert.match(landedConflict, /^resolved-by-(architect|dev)\n$/);
  const wtState = await api(`/api/runs/${encodeURIComponent(wtRun)}/crew/state`);
  assert.deepEqual(wtState.integration_blockers, {});
  recordStep(evidence, '12_worktree_p3_trunk_ui', true,
    `default worktree crew ${wtRun}; conflict fixed by ${fixInv.id}; chip/branch/diffstat rendered; landed ${landedConflict.trim()}`);
  await trunkDrawer.getByRole('button', { name: 'Close', exact: true }).click();

  // Phone viewport against the same real run: Team Chat is the primary crew
  // surface, recipient selection and Details navigation work, artifacts render,
  // and the narrow layout has no horizontal overflow.
  const phone = await browser.newPage({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  phone.on('pageerror', e => evidence.browserErrors.push(`phone pageerror: ${e.message}`));
  phone.on('console', msg => {
    if (msg.type() === 'error' && !/net::ERR|Failed to load resource/.test(msg.text())) evidence.browserErrors.push(`phone console: ${msg.text()}`);
  });
  await phone.goto(`${url}/#run=${encodeURIComponent(runId)}`);
  await phone.locator('.crew-chat').waitFor({ timeout: 10000 });
  await phone.getByText('RESTART-CONTINUED: saved team history visible', { exact: false }).waitFor();
  await phone.getByRole('button', { name: 'Pause auto', exact: true }).click();
  await phone.locator('.crew-auto.paused').waitFor();
  await phone.getByRole('button', { name: 'Resume', exact: true }).click();
  await phone.locator('.crew-auto:not(.paused)').waitFor();
  await sendToMember(phone, 'architect', 'PHONE-CHECK: continue once from the phone');
  await waitMessage(phone, runId, 'PHONE-CONTINUED: mobile interaction visible');
  const phoneResult = phone.locator('.crew-message', { hasText: 'PHONE-CONTINUED' }).last();
  await phoneResult.getByRole('button', { name: 'Details', exact: true }).click();
  await phone.locator('.phone-node-panel .crew-inspector').waitFor();
  await phone.locator('.phone-node-panel').getByRole('button', { name: 'Output', exact: true }).click();
  await phone.getByText('PHONE-CONTINUED: mobile interaction visible', { exact: false }).waitFor();
  await phone.locator('.phone-node-panel').getByRole('button', { name: '← Team Chat', exact: true }).click();
  await phone.locator('.crew-chat').waitFor();
  await sendToMember(phone, 'architect', 'LONG-STOP: mobile invocation stop');
  await waitApi('phone-stop invocation running', async () => {
    const inv = (await crewInvocations(runId)).at(-1);
    return inv?.member === 'architect' && inv.status === 'running' && inv;
  });
  await phone.locator('.crew-working').getByRole('button', { name: 'Stop', exact: true }).first().click();
  await waitApi('phone invocation stopped', async () => {
    const inv = (await crewInvocations(runId)).at(-1);
    return inv?.member === 'architect' && ['stopped', 'cancelled', 'failed'].includes(inv.status) && inv;
  });
  const overflow = await phone.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
  assert.ok(overflow <= 1, `phone horizontal overflow ${overflow}`);
  evidence.phone = { teamChat: true, details: true, pauseResume: true, stopInvocation: true, horizontalOverflow: overflow };

  evidence.messages = (await crewMessages(runId)).map(m => ({ seq: m.seq, kind: m.kind, author: m.author, to: m.to, body: m.body, artifacts: m.artifacts || [] }));
  evidence.artifacts = (await api(`/api/runs/${encodeURIComponent(runId)}/crew/artifacts`)).artifacts
    .map(a => ({ id: a.id, name: a.name, kind: a.kind, member: a.member, invocation_id: a.invocation_id, bytes: a.bytes }));
  assert.deepEqual(evidence.browserErrors, []);
  await writeFile(join(root, 'evidence.json'), JSON.stringify(evidence, null, 2));
  console.log(JSON.stringify({ ok: true, root, runId, mvp: evidence.mvp, phone: evidence.phone, embedded: evidence.embedded, artifacts: evidence.artifacts.length, messages: evidence.messages.length }, null, 2));
} catch (e) {
  evidence.error = e.stack || String(e);
  evidence.serverLog = serverLog;
  await writeFile(join(root, 'evidence.json'), JSON.stringify(evidence, null, 2)).catch(() => {});
  console.error(`crew.e2e failed; evidence: ${join(root, 'evidence.json')}\n${e.stack || e}`);
  if (serverLog.stderr) console.error('--- zori ui stderr ---\n' + serverLog.stderr.slice(-4000));
  process.exitCode = 1;
} finally {
  await browser?.close().catch(() => {});
  if (server?.exitCode === null) await stop().catch(() => server.kill('SIGKILL'));
}
