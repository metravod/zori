// Opt-in browser + real server regression. Build first: cargo build
// Install Playwright outside the repo, then:
// ZORI_PLAYWRIGHT_MODULE=/tmp/tools/node_modules/playwright/index.mjs node web/settings.e2e.mjs
// ZORI_CHROME may override the locally installed Chrome executable.
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile, readFile, chmod, realpath } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { resolve, join } from 'node:path';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import net from 'node:net';
const { chromium } = await import(process.env.ZORI_PLAYWRIGHT_MODULE || 'playwright');
const root = await realpath(await mkdtemp(join(tmpdir(), 'zori-cwd-review-')));
const A = join(root, 'A'), B = join(root, 'B'), home = join(root, 'home');
await Promise.all([A, B, join(home, '.zori')].map(p => mkdir(p, { recursive: true })));
const proposalText = ['plan', '```zori-flow', 'name: proposal', 'tasks:', '  - id: own', '    harness: probe', '    workspace: flow', `    cwd: ${A}`, '    in: own', '  - id: fallback', '    harness: probe', '    in: fallback', '```'].join('\n');
await writeFile(join(root, 'probe.py'), `import os,sys\nprint('CWD='+os.getcwd(), flush=True)\nif 'PROPOSE_CWD' in ' '.join(sys.argv):\n print(${JSON.stringify(proposalText)})\n`);
await writeFile(join(home, '.zori/harnesses.yml'), `probe:\n  command: [/usr/bin/python3, ${join(root, 'probe.py')}]\n  transcript_chat: true\n  model_flag: --model\n  models_cmd: [/bin/echo, test]\n`);
const sock = net.createServer(); sock.listen(0, '127.0.0.1'); await once(sock, 'listening');
const port = sock.address().port; await new Promise(r => sock.close(r));
const url = `http://127.0.0.1:${port}`;
let server, browser;
const delay = ms => new Promise(r => setTimeout(r, ms));
async function start() {
  server = spawn(resolve(process.env.CARGO_TARGET_DIR || 'target', 'debug/zori'), ['ui', '--bind', `127.0.0.1:${port}`, '--runs-root', join(root, 'runs'), '--flows-root', join(root, 'flows')], {
    cwd: root, env: { ...process.env, HOME: home, ZORI_WEB_DIR: resolve('web') }, stdio: ['ignore', 'pipe', 'pipe'] });
  server.stderr.on('data', d => process.stderr.write(d));
  for (let i = 0; i < 100; i++) { try { if ((await fetch(url + '/api/settings')).ok) return; } catch {} await delay(50); }
  throw Error('server failed to start');
}
async function stop() { const done = once(server, 'exit'); server.kill('SIGINT'); await done; }
const evidence = [];
try {
  await start();
  browser = await chromium.launch({ executablePath: process.env.ZORI_CHROME || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', headless: true });
  const page = await browser.newPage({ viewport: { width: 1600, height: 1000 } });
  const errors = []; page.on('pageerror', e => errors.push(e.message));
  await page.goto(url);
  const until = async (fn, arg) => {
    for (let i = 0; i < 200; i++) { if (await page.evaluate(fn, arg)) return; await delay(50); }
    throw Error('Condition timed out: ' + fn);
  };
  const picker = page.locator('.picker');
  await picker.waitFor();
  assert.equal(await picker.getByRole('button', { name: 'Cancel', exact: true }).count(), 0);
  let patches = 0; page.on('request', r => { if (r.method() === 'PATCH' && r.url().endsWith('/api/settings')) patches++; });
  await picker.locator('input').press('Enter'); assert.equal(patches, 0);
  await picker.locator('input').fill(join(root, 'missing'));
  const invalid = page.waitForResponse(r => r.url().endsWith('/api/settings') && r.request().method() === 'PATCH');
  await picker.getByRole('button', { name: 'Save', exact: true }).click();
  assert.equal((await invalid).status(), 400); await picker.locator('.err').waitFor();
  await picker.locator('input').fill(A + '/.');
  await picker.getByRole('button', { name: 'Save', exact: true }).click();
  await picker.waitFor({ state: 'detached' });
  const folder = page.getByTitle('Project folder', { exact: true });
  assert.equal(await folder.innerText(), A);
  await stop(); await start(); await page.reload();
  await until(a => document.querySelector('[title="Project folder"]')?.textContent.trim() === a, A);
  // Replacement cancellation, real 500 persistence failure and retry.
  await folder.click(); await picker.locator('input').fill(B); await picker.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal(await folder.innerText(), A);
  await folder.click(); assert.equal(await picker.locator('input').inputValue(), A);
  await picker.locator('input').fill(B); await chmod(join(home, '.zori'), 0o500);
  const failed = page.waitForResponse(r => r.url().endsWith('/api/settings') && r.request().method() === 'PATCH');
  await picker.getByRole('button', { name: 'Save', exact: true }).click(); assert.equal((await failed).status(), 500);
  await picker.locator('.err').waitFor(); assert.equal(await folder.innerText(), A);
  assert.equal(JSON.parse(await readFile(join(home, '.zori/settings.json'))).default_cwd, A);
  assert.equal(await picker.locator('input').inputValue(), B);
  await chmod(join(home, '.zori'), 0o700); await picker.getByRole('button', { name: 'Cancel', exact: true }).click();
  // Hold a real PATCH in flight: Enter/double submit and dismiss cannot race it.
  let release, entered;
  const enteredPromise = new Promise(r => { entered = r; });
  const releasePromise = new Promise(r => { release = r; });
  await page.route('**/api/settings', async r => { entered(); await releasePromise; await r.continue(); });
  await folder.click(); await picker.locator('input').fill(A);
  const countBefore = patches;
  await picker.getByRole('button', { name: 'Save', exact: true }).click(); await enteredPromise;
  await picker.locator('input').dispatchEvent('keydown', { key: 'Enter' });
  assert.equal(patches, countBefore + 1);
  assert.equal(await picker.getByRole('button', { name: 'Cancel', exact: true }).isDisabled(), true);
  await page.locator('.scrim').click({ position: { x: 5, y: 5 } }); assert.equal(await picker.count(), 1);
  release(); await picker.waitFor({ state: 'detached' }); await page.unroute('**/api/settings');
  // All graph UI actions below use the production components, store and HTTP.
  const planner = page.getByTitle('Planner (supermodel)');
  await planner.click();
  const plannerModel = page.getByLabel('Planner model');
  assert.equal(await plannerModel.isDisabled(), true);
  await page.locator('.d-rail .d-nav').getByRole('button', { name: 'Fleet' }).click();
  await page.getByRole('button', { name: 'Edit fleet' }).click();
  await page.getByRole('button', { name: 'probe', exact: true }).click();
  await page.getByRole('button', { name: 'probe · test' }).click();
  await page.getByRole('button', { name: 'Save fleet' }).click();
  await page.getByRole('button', { name: 'Edit fleet' }).waitFor();
  assert.deepEqual(JSON.parse(await readFile(join(home, '.zori/fleet.json'))), { models: [{ harness: 'probe', model: 'test' }], huskies: [] });
  assert.equal((await plannerModel.innerText()).trim(), 'probe · test');
  await page.getByRole('button', { name: 'Edit fleet' }).click();
  await page.getByRole('button', { name: 'probe · test' }).first().click();
  await page.getByRole('button', { name: 'Cancel', exact: true }).click();
  assert.equal((await plannerModel.innerText()).trim(), 'probe · test');
  await planner.click();
  await page.locator('.fl').filter({ hasText: 'probe' }).first().click();
  await page.getByPlaceholder('What should this agent do?').fill('first');
  const cwdInput = () => page.getByRole('textbox', { name: 'Working directory', exact: true });
  assert.equal(await cwdInput().inputValue(), A);
  await folder.click(); await picker.locator('input').fill(B); await picker.getByRole('button', { name: 'Save', exact: true }).click();
  await picker.waitFor({ state: 'detached' });
  await page.locator('.fl').filter({ hasText: 'probe' }).first().click();
  await page.getByPlaceholder('What should this agent do?').fill('second');
  assert.equal(await cwdInput().inputValue(), B);
  // Save / reopen through store: selectors are the only boundary skipped here.
  const store = async (code, arg) => page.evaluate(async ({ code, arg }) => {
    const m = await import('/web/store.js'); return await new Function('m', 'arg', `return (async()=>{${code}})()`)(m, arg);
  }, { code, arg });
  await store('await m.savePipeline(); await m.refreshPipelines(); await m.openPipeline(m.S.pipelines[0].path);');
  const before = await store('return m.S.flow.tasks.map(t=>({id:t.id,cwd:t.cwd}));');
  assert.deepEqual(before.map(t => t.cwd), [A, B]);
  await page.getByRole('button', { name: /Run flow/ }).click();
  await until(async () => { const m = await import('/web/store.js'); return m.S.snap?.status === 'completed'; });
  let run = await store('return m.S.runId;');
  async function check(id, expected) {
    const snap = await (await fetch(`${url}/api/runs/${id}`)).json();
    const flow = await (await fetch(`${url}/api/runs/${id}/flow`)).json();
    const disk = await (await fetch(`${url}/api/flows/open?path=${encodeURIComponent(snap.flow_path)}`)).json();
    assert.ok(disk.flow, JSON.stringify(disk));
    await writeFile(join(root, id + '-saved.yml'), await readFile(snap.flow_path));
    for (const [node, cwd] of Object.entries(expected)) {
      // Cross-check attempt metadata as well as the server's persisted flow.
      const { readdir } = await import('node:fs/promises');
      const safe = node.replace(/[^a-zA-Z0-9_]/g, c => '-' + c.charCodeAt(0).toString(16));
      const attempts = join(root, 'runs', id, 'tasks', safe);
      const dirs = (await readdir(attempts)).filter(d => /^(r|t)[0-9]+(-[0-9]+)?$/.test(d)).sort((a,b)=>a.localeCompare(b, undefined, {numeric:true}));
      const meta = JSON.parse(await readFile(join(attempts, dirs.at(-1), 'meta.json')));
      const task = flow.tasks.find(t => t.id === node), diskTask = disk.flow.tasks.find(t => t.id === node);
      // The rerun persistence gate covers the run-owned flow file, so the
      // saved spec must always match the effective one.
      assert.equal(diskTask.cwd, task.cwd);
      assert.equal(diskTask.workspace, task.workspace);
      assert.equal(task.cwd ?? (task.workspace === 'flow' ? flow.cwd : null), cwd);
      // A/B are outside Git. Automatic workspace runs in scratch even with a
      // configured project cwd, while an in-place task runs in that directory.
      const actualCwd = task.workspace === 'flow' ? cwd : join(attempts, 'work');
      assert.equal(meta.cwd, actualCwd);
      assert.ok(snap.nodes[node].output.includes('CWD=' + actualCwd), node);
      evidence.push({ run: id, node, taskCwd: task.cwd ?? null, diskTaskCwd: diskTask.cwd ?? null, flowCwd: flow.cwd ?? null, workspace: task.workspace ?? 'automatic', actualCwd });
    }
  }
  await check(run, Object.fromEntries(before.map(t => [t.id, t.cwd])));
  await page.getByTitle('Planner (supermodel)').click();
  await page.locator('.steer textarea').fill('PROPOSE_CWD');
  await page.getByRole('button', { name: 'Send', exact: false }).click();
  await until(async () => { const m = await import('/web/store.js'); return m.plannerNode()?.proposal?.valid; });
  const chat = await store('return m.S.chat;'); await check(chat, { chat: B });
  await page.getByRole('button', { name: 'Place on canvas', exact: true }).click();
  const drafts = await store('return m.S.drafts;'); assert.equal(drafts.own.cwd, A); assert.equal(drafts.fallback.cwd, B);
  await store("m.focusNode('own');");
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await cwdInput().fill(B);
  await page.getByRole('button', { name: /Run 2 new/ }).click();
  await until(async () => { const m = await import('/web/store.js'); return m.S.snap?.nodes.own?.status === 'done' && m.S.snap?.nodes.fallback?.status === 'done'; });
  await check(run, { own: B, fallback: B });
  // Edit an already executed node; then save and reopen it.
  await store("m.focusNode('own');"); await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Edit settings', exact: true }).click();
  await cwdInput().fill(A);
  await page.route('**/rerun', r => r.fulfill({ status: 400, body: 'rejected edit' }));
  await page.getByRole('button', { name: 'Run options', exact: true }).click();
  await page.getByRole('button', { name: /Rerun with changes/ }).first().click();
  await page.getByText('rejected edit', { exact: true }).waitFor();
  assert.equal(await cwdInput().inputValue(), A);
  if (await page.getByRole('button', { name: /Rerun with changes/ }).count() === 0) {
    await page.getByRole('button', { name: 'Run options', exact: true }).click();
  }
  assert.equal(await page.getByRole('button', { name: /Rerun with changes/ }).first().isEnabled(), true);
  await page.unroute('**/rerun');
  await page.getByRole('button', { name: /Rerun with changes/ }).first().click();
  await until(async a => { const m = await import('/web/store.js'); return m.S.flow.tasks.find(t=>t.id==='own')?.cwd === a && m.S.snap.nodes.own.status === 'done'; }, A);
  await page.getByRole('button', { name: 'Edit settings', exact: true }).click();
  assert.equal(await cwdInput().inputValue(), A); await check(run, { own: A });
  await store('await m.savePipeline(); await m.refreshPipelines();');
  const savedPath = await store('return m.S.pipelines[0].path;');
  const explicitSave = await (await fetch(`${url}/api/flows/open?path=${encodeURIComponent(savedPath)}`)).json();
  assert.equal(explicitSave.flow.tasks.find(t => t.id === 'own').cwd, A);
  await store('await m.openRun(m.S.runId);');
  assert.equal(await store("return m.S.flow.tasks.find(t=>t.id==='own').cwd;"), A);
  // Direct proposal launch must resolve its new tasks just like placement.
  await store('await m.runProposal(m.plannerNode().proposal);');
  await until(async old => { const m = await import('/web/store.js'); return m.S.runId !== old && m.S.snap?.status === 'completed'; }, run);
  await check(await store('return m.S.runId;'), { own: A, fallback: B });
  // Legacy graph merge: real store + real runner; only fixture injection skips UI.
  await store(`m.newCanvas(); m.set({flow:{name:'legacy',cwd:arg.A,tasks:[{id:'isolated',harness:'probe',in:'old'},{id:'flow',harness:'probe',workspace:'flow',in:'old'}]}});
    m.applyProposal({spec:{tasks:[{id:'isolated',harness:'probe',cwd:arg.B},{id:'flow',harness:'probe',cwd:arg.B},{id:'new',harness:'probe',in:'new'}]}});
    if(m.S.flow.tasks.slice(0,2).some(t=>t.cwd)) throw Error('legacy cwd overwritten');
    await m.runDrafts();`, { A, B });
  await until(async () => { const m = await import('/web/store.js'); return m.S.flow.name === 'legacy' && m.S.snap?.status === 'completed'; });
  const legacy = await store('return m.S.runId;');
  await check(legacy, { isolated: null, flow: A, new: B });
  await store(`m.applyProposal({spec:{tasks:[{id:'isolated',cwd:arg},{id:'flow',cwd:arg},{id:'live',harness:'probe',in:'live'}]}}); await m.runDrafts();`, B);
  await until(async () => { const m = await import('/web/store.js'); return m.S.snap?.nodes.live?.status === 'done'; });
  await check(legacy, { isolated: null, flow: A, live: B });
  // Rerun persistence (server fix 2026-11-28): the Brief cwd edit on a
  // graph-patched run survives a server restart — the reload must use the
  // edited path, not the pre-edit one the run was booted with.
  await stop(); await start();
  const reloaded = await (await fetch(`${url}/api/runs/${run}/flow`)).json();
  const restartCwd = reloaded.tasks.find(t => t.id === 'own').cwd;
  assert.equal(restartCwd, A);
  evidence.push({ run, node: 'own', afterRestartCwd: restartCwd, expectedEditedCwd: A });
  console.log('Rerun persistence after restart:', { restartCwd, expectedEditedCwd: A });
  // Boot GET failure must be visible, rather than a fictitious clean config.
  await page.route('**/api/settings', r => r.fulfill({ status: 500, body: 'settings unavailable' }));
  await page.reload(); await page.getByText('settings unavailable', { exact: true }).waitFor();
  assert.equal(await picker.count(), 0); await folder.click(); await picker.waitFor();
  assert.deepEqual(errors, []);
  await writeFile(join(root, 'evidence.json'), JSON.stringify(evidence, null, 2));
  console.log(JSON.stringify({ root, evidence, browserErrors: errors }, null, 2));
} finally {
  await chmod(join(home, '.zori'), 0o700);
  await browser?.close(); if (server?.exitCode === null) await stop();
}
