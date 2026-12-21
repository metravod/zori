// Opt-in Chromium regression for the desktop right inspector. The harness uses
// production components and stylesheet with fixture data only; no server or
// paid agent is contacted.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

const { chromium } = await import(process.env.ZORI_PLAYWRIGHT_MODULE || 'playwright');
const browser = await chromium.launch({ executablePath: process.env.ZORI_CHROME, headless: true });
let artifactMode = 'ok';

async function staticPage(context) {
  const page = await context.newPage();
  await page.route('http://desktop.test/**', async route => {
    const url = new URL(route.request().url());
    const path = url.pathname;
    if (path === '/') {
      return route.fulfill({ contentType: 'text/html', body: `<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">
        <link rel="stylesheet" href="/styles.css"><div id="app"></div>` });
    }
    if (path.endsWith('.js') || path === '/styles.css') {
      return route.fulfill({ path: fileURLToPath(new URL('.' + path, import.meta.url)) });
    }
    if (path.endsWith('/nodes/peer/artifacts')) {
      if (artifactMode === 'error') return route.fulfill({ status: 500, contentType: 'application/json', body: '{"error":"scan failed"}' });
      return route.fulfill({ contentType: 'application/json', body: JSON.stringify({ files: [
        { path: 'tasks/peer/r0/err.txt', name: 'err.txt', label: 'stderr · r0', kind: 'stderr', attempt: 'r0', bytes: 31 },
        { path: 'tasks/peer/result.patch', name: 'result.patch', label: 'patch', kind: 'patch', bytes: 128 },
      ] }) });
    }
    if (path.endsWith('/nodes/empty/artifacts')) {
      if (artifactMode === 'error') return route.fulfill({ status: 500, contentType: 'application/json', body: '{"error":"scan failed"}' });
      return route.fulfill({ contentType: 'application/json', body: '{"files":[]}' });
    }
    if (path.endsWith('/artifact')) {
      return route.fulfill({ contentType: 'text/plain; charset=utf-8', body: 'stderr fixture — диагностика кириллицей' });
    }
    return route.abort();
  });
  await page.goto('http://desktop.test/');
  return page;
}

async function installNodeHarness(page) {
  await page.evaluate(async () => {
    const [{ html, render }, panels, store] = await Promise.all([
      import('/vendor/preact-htm.js'), import('/panels.js'), import('/store.js'),
    ]);
    window.panels = panels;
    window.store = store;
    window.resetStore = (patch = {}) => store.set({
      narrow: false, right: 'node', sel: [], runId: null, snap: null, chat: null, chatSnap: null,
      flow: { name: 'fixture', tasks: [] }, pos: {}, drafts: {}, details: {}, runs: [], fleet: [], harnesses: [],
      settings: { default_cwd: '/project' }, toast: null, nodeTabRequest: null, ...patch,
    });
    function Host() {
      const s = store.useStore();
      return html`<div class="app desktop" style="--inspector:430px"><aside class="panel p-right d-inspector"><${panels.NodePanel} s=${s} /></aside></div>`;
    }
    render(html`<${Host} />`, document.querySelector('#app'));
  });
  // Let Preact flush the store subscription effect before fixtures replace the blank state.
  await page.waitForTimeout(60);
}

async function installPlannerHarness(page) {
  await page.evaluate(async () => {
    const [{ html, render }, panels, store] = await Promise.all([
      import('/vendor/preact-htm.js'), import('/panels.js'), import('/store.js'),
    ]);
    window.panels = panels;
    window.store = store;
    window.resetStore = (patch = {}) => store.set({
      narrow: false, right: 'planner', sel: [], runId: null, snap: null, chat: null, chatSnap: null,
      flow: { name: 'canvas', tasks: [] }, pos: {}, drafts: {}, details: {}, runs: [], fleet: [], harnesses: [],
      settings: { default_cwd: '/project' }, toast: null, plannerPick: null, ...patch,
    });
    window.EventSource = class {
      constructor(url) { this.url = url; }
      addEventListener() {}
      close() {}
      set onerror(_) {}
    };
    function Host() {
      const s = store.useStore();
      const composer = panels.usePlannerComposer();
      return html`<div class="app desktop" style="--inspector:430px"><aside class="panel p-right d-inspector"><${panels.PlannerPanel} s=${s} composer=${composer} /></aside></div>`;
    }
    render(html`<${Host} />`, document.querySelector('#app'));
  });
  await page.waitForTimeout(60);
}

function captureApi(page) {
  return page.evaluate(() => {
    window.apiCalls = [];
    window.fetch = async (url, options = {}) => {
      const text = String(url);
      const body = typeof options.body === 'string' ? JSON.parse(options.body) : options.body;
      window.apiCalls.push({ url: text, body, method: options.method || 'GET' });
      if (text.includes('/details')) {
        return new Response(JSON.stringify({ node: 'a', rev: 1, instance: 1, detail_epoch: 0, detail_version: 'd1', reset: true,
          turn_count: 1, output_len: 0, stderr_len: 0, turns: [{ role: 'agent', text: 'recovered detail', ts: 9 }], output: '', stderr: '', messages: [] }));
      }
      if (text === '/api/chats') return new Response(JSON.stringify({ run_id: 'chat-new' }));
      if (text === '/api/runs') return new Response(JSON.stringify([]));
      if (text.includes('/run-proposal')) return new Response(JSON.stringify({ run_id: 'new-run' }));
      return new Response('{}');
    };
  });
}

const wideTable = '| artifact | explanation | owner | status |\n|---|---|---|---|\n' + Array(2).fill('| a-very-long-artifact-name-that-cannot-fit | evidence with a long unbroken supervisorcalifragilistic token | implement-dialogue | verified |').join('\n');
const longTurn = `Investigating the desktop inspector.\n\n\`\`\`js\nconst answer = computeVeryLongExpressionWithoutBreaks();\n\`\`\`\n\n${'Tool output line with detail.\n'.repeat(42)}\n\n${wideTable}`;
const longContext = 'Detailed coordination context that should start collapsed. '.repeat(18);

try {
  // ── A6/A7: desktop chat transcript, context folding, one answer, tabs,
  // drafts and follow-tail behavior.
  {
    const context = await browser.newContext({ viewport: { width: 430, height: 850 } });
    const page = await staticPage(context);
    await installNodeHarness(page);
    await page.evaluate(async ({ longTurn, longContext }) => {
      const a = {
        id: 'a', status: 'waiting', harness: 'probe', model: 'model-a', detail_version: null,
        task: { in: 'Implement the desktop chat.', harness: 'probe' }, depends_on: [], output: '', stderr: '',
        review_verdict: { verdict: 'approved', target: 'implementation-node', round: 2, summary: longContext, findings: ['first finding'] },
        messages: [{ from: 'planner', to: 'a', body: longContext, ts: 4 }],
        questions: [{ id: 'q1', text: 'Proceed with the proposal?', options: ['yes', 'no'] }],
        turns: [
          { role: 'human', text: 'Implement the desktop chat.', ts: 1 },
          { role: 'agent', text: longTurn, ts: 2 },
          { role: 'system', label: 'watchdog', text: 'extended deadline +60s', ts: 3 },
          { role: 'human', text: 'Implement the desktop chat.', ts: 4 },
        ],
      };
      const b = { id: 'b', status: 'done', output: 'done', session: 'done-session', harness: 'probe', task: { in: 'Second node' }, depends_on: [], questions: [], turns: [] };
      window.resetStore({
        runId: 'run-a', sel: ['a'], right: 'node',
        flow: { name: 'fixture', tasks: [{ id: 'a', harness: 'probe', in: 'Implement the desktop chat.' }, { id: 'b', harness: 'probe', in: 'Second node' }] },
        snap: { status: 'running', nodes: { a, b }, messages: a.messages }, fleet: [{ harness: 'alt', model: 'model' }],
      });
      window.fixtureA = a;
      window.fixtureB = b;
    }, { longTurn, longContext });

    assert.equal(await page.locator('.turn.role-human').count(), 2, 'brief lead plus one later repetition');
    const humanTexts = await page.locator('.turn.role-human .turn-body').allTextContents();
    assert.deepEqual(humanTexts.map((x) => x.trim()), ['Implement the desktop chat.', 'Implement the desktop chat.']);
    assert.equal((await page.locator('.np-log').innerText()).match(/Implement the desktop chat\./g).length, 2, 'assignment appears once at the start and once only as a later turn');
    assert.equal(await page.locator('.context-card').count(), 2);
    assert.equal(await page.locator('.context-detail').count(), 0, 'long verdict/messages start collapsed');
    await page.locator('.context-card').first().locator('.context-summary').click();
    assert.ok((await page.locator('.context-detail').first().innerText()).includes('implementation-node'));
    assert.ok((await page.locator('.context-detail').first().innerText()).includes('round 2'));
    await page.locator('.context-card').nth(1).locator('.context-summary').click();
    assert.ok((await page.locator('.context-detail').nth(1).innerText()).includes('Detailed coordination context'));
    const noHorizontalOverflow = await page.evaluate(() => ({
      log: document.querySelector('.np-log').scrollWidth - document.querySelector('.np-log').clientWidth,
      doc: document.documentElement.scrollWidth - document.documentElement.clientWidth,
    }));
    assert.ok(noHorizontalOverflow.log <= 1 && noHorizontalOverflow.doc <= 1, JSON.stringify(noHorizontalOverflow));

    // Manual tab selection survives compact snapshot replacement.
    await page.getByRole('button', { name: 'Settings' }).click();
    await page.evaluate(() => {
      const s = window.store.S;
      window.store.set({ snap: { ...s.snap, rev: (s.snap.rev || 0) + 1, nodes: { ...s.snap.nodes } } });
    });
    assert.equal(await page.getByRole('button', { name: 'Settings' }).getAttribute('aria-pressed'), 'true');

    // Composer drafts are isolated by run/node/question and restored exactly.
    await page.getByRole('button', { name: 'Chat' }).click();
    await page.locator('.np-compose textarea').fill('draft for A');
    await page.evaluate(() => window.store.set({ sel: ['b'] }));
    assert.equal(await page.locator('.np-compose textarea').inputValue(), '');
    await page.locator('.np-compose textarea').fill('draft for B');
    await page.evaluate(() => window.store.set({ sel: ['a'] }));
    assert.equal(await page.locator('.np-compose textarea').inputValue(), 'draft for A');
    await page.evaluate(() => window.store.set({ runId: 'run-b' }));
    assert.equal(await page.locator('.np-compose textarea').inputValue(), '', 'same node id in another run starts with its own empty draft');
    await page.evaluate(() => window.store.set({ runId: 'run-a' }));
    assert.equal(await page.locator('.np-compose textarea').inputValue(), 'draft for A');

    // A scrolled-up reader is not pulled back down when a new turn lands.
    if (await page.locator('.turn-fold').count()) await page.locator('.turn-fold').first().click();
    await page.waitForTimeout(80);
    const metricsBefore = await page.evaluate(() => {
      const el = document.querySelector('.np-body');
      el.scrollTop = 0;
      el.dispatchEvent(new Event('scroll'));
      return { scrollHeight: el.scrollHeight, clientHeight: el.clientHeight };
    });
    assert.ok(metricsBefore.scrollHeight > metricsBefore.clientHeight, JSON.stringify(metricsBefore));
    await page.evaluate(() => {
      const s = window.store.S;
      const a = s.snap.nodes.a;
      window.store.set({ snap: { ...s.snap, nodes: { ...s.snap.nodes, a: { ...a, turns: [...a.turns, { role: 'agent', text: 'new activity', ts: 8 }] } } } });
    });
    await page.waitForTimeout(80);
    assert.equal(await page.evaluate(() => document.querySelector('.np-body').scrollTop), 0);

    // One answer produces exactly one answer request, even on a double activation.
    await captureApi(page);
    await page.locator('.np-compose textarea').fill('yes, proceed');
    await page.locator('.send-round').click({ clickCount: 2 });
    await page.waitForTimeout(100);
    const answers = await page.evaluate(() => window.apiCalls.filter((c) => c.url.includes('/answer')));
    assert.equal(answers.length, 1, JSON.stringify(answers));
    assert.equal(answers[0].body.question_id, 'q1');
    assert.equal(answers[0].body.text, 'yes, proceed');
    assert.equal(await page.locator('.np-compose textarea').inputValue(), '');
    await context.close();
  }

  // ── A7: lazy-detail error is explicit and Retry hydrates the selected node.
  {
    const context = await browser.newContext({ viewport: { width: 430, height: 850 } });
    const page = await staticPage(context);
    await installNodeHarness(page);
    await page.evaluate(() => {
      const n = { id: 'a', status: 'running', harness: 'probe', task: { in: 'Recover' }, depends_on: [], questions: [], detail_version: 'd1', turns_count: 1 };
      window.resetStore({
        runId: 'run-a', sel: ['a'],
        flow: { name: 'fixture', tasks: [{ id: 'a', harness: 'probe', in: 'Recover' }] },
        snap: { rev: 1, instance: 1, status: 'running', nodes: { a: n } },
        details: { 'run-a\0a': { _detail_error: 'detail boom' } },
      });
    });
    await captureApi(page);
    await page.waitForSelector('.lazy-error');
    assert.ok((await page.locator('.lazy-error').innerText()).includes('detail boom'));
    await page.getByRole('button', { name: 'Retry' }).click();
    await page.waitForFunction(() => document.body.innerText.includes('recovered detail'));
    const detailCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.includes('/details')).length);
    assert.equal(detailCalls, 1);
    await context.close();
  }

  // ── A8: draft editing, settings preservation, pending save versus execute,
  // scoped stop, and terminal restart/continue actions.
  {
    const context = await browser.newContext({ viewport: { width: 430, height: 850 } });
    const page = await staticPage(context);
    await installNodeHarness(page);
    await page.evaluate(() => {
      window.resetStore({
        runId: null, sel: ['draft-node'],
        flow: { name: 'fixture', tasks: [{ id: 'draft-node', harness: 'alpha', model: 'a1', in: '', permission_mode: 'default', depends_on: [] }] },
        harnesses: [
          { id: 'alpha', is_agent: true, supports_model: true, permission_modes: [{ id: 'default', label: 'Default' }, { id: 'bypass', label: 'Bypass' }] },
          { id: 'beta', is_agent: true, supports_model: true, permission_modes: [{ id: 'plan', label: 'Plan' }, { id: 'edits', label: 'Edits' }] },
        ],
      });
    });
    assert.equal(await page.getByRole('button', { name: 'Settings' }).getAttribute('aria-pressed'), 'true');
    await page.getByLabel('Task').fill('Build the fixture');
    assert.equal(await page.evaluate(() => window.store.S.flow.tasks[0].in), 'Build the fixture');
    await page.getByRole('button', { name: 'Chat' }).click();
    await page.getByRole('button', { name: 'Settings' }).click();
    assert.equal(await page.getByLabel('Task').inputValue(), 'Build the fixture');
    await page.getByLabel('Harness').selectOption('beta');
    assert.equal(await page.getByLabel('Agent mode').inputValue(), '');

    // Pending save uses update-node only; it must not execute a rerun.
    await page.evaluate(() => {
      const n = { id: 'pending-node', status: 'pending', harness: 'probe', task: { in: 'Wait' }, depends_on: [], questions: [], turns: [] };
      window.resetStore({
        runId: 'run-a', sel: ['pending-node'],
        flow: { name: 'fixture', tasks: [{ id: 'pending-node', harness: 'probe', in: 'Wait' }] },
        snap: { status: 'running', nodes: { 'pending-node': n } },
      });
    });
    await captureApi(page);
    await page.getByRole('button', { name: 'Settings' }).click();
    await page.getByRole('button', { name: 'Edit settings' }).click();
    await page.getByLabel('Expected output').fill('A saved expectation');
    await page.getByRole('button', { name: 'Chat' }).click();
    await page.getByRole('button', { name: 'Settings' }).click();
    assert.equal(await page.getByLabel('Expected output').inputValue(), 'A saved expectation', 'unsaved settings survive tab switching');
    await page.getByRole('button', { name: 'Apply before start' }).click();
    await page.waitForTimeout(100);
    const calls = await page.evaluate(() => window.apiCalls);
    assert.equal(calls.filter((c) => c.url.endsWith('/update-node')).length, 1, JSON.stringify(calls));
    assert.equal(calls.filter((c) => c.url.endsWith('/rerun')).length, 0, JSON.stringify(calls));

    // Stop node sends exactly the node scope. Run-wide stop remains outside this control.
    await page.evaluate(() => {
      const n = { id: 'live-node', status: 'running', harness: 'probe', task: { in: 'Run' }, depends_on: [], questions: [], turns: [] };
      window.resetStore({
        runId: 'run-a', sel: ['live-node'],
        flow: { name: 'fixture', tasks: [{ id: 'live-node', harness: 'probe', in: 'Run' }] },
        snap: { status: 'running', nodes: { 'live-node': n } },
      });
      window.apiCalls = [];
    });
    await page.locator('.np-stop-inline').click();
    await page.waitForTimeout(80);
    const stopCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.endsWith('/stop')));
    assert.equal(stopCalls.length, 1);
    assert.deepEqual(stopCalls[0].body, { node: 'live-node' });

    // Terminal nodes expose enabled rerun actions; live nodes expose them only disabled.
    await page.evaluate(() => {
      const n = { id: 'failed-node', status: 'failed', harness: 'probe', task: { in: 'Fix' }, depends_on: [], questions: [], turns: [] };
      window.resetStore({
        runId: 'run-a', sel: ['failed-node'], flow: { name: 'fixture', tasks: [{ id: 'failed-node', harness: 'probe', in: 'Fix' }] },
        snap: { status: 'running', nodes: { 'failed-node': n } }, fleet: [{ harness: 'alt', model: 'model' }],
      });
    });
    await page.locator('.np-more').click();
    assert.equal(await page.locator('.node-sheet .btn').first().isEnabled(), true);
    await page.keyboard.press('Escape');
    await page.evaluate(() => {
      const s = window.store.S;
      const n = { ...s.snap.nodes['failed-node'], id: 'running-node', status: 'running' };
      window.store.set({
        sel: ['running-node'],
        flow: { name: 'fixture', tasks: [{ id: 'running-node', harness: 'probe', in: 'Fix' }] },
        snap: { ...s.snap, nodes: { 'running-node': n } },
      });
    });
    await page.locator('.np-more').click();
    assert.equal(await page.locator('.node-sheet .btn').first().isEnabled(), false);
    assert.ok((await page.locator('.node-sheet').innerText()).includes('unlock'));

    // Editing a completed task makes restart and continuation explicit.
    await page.keyboard.press('Escape');
    await page.evaluate(() => {
      const n = { id: 'done-node', status: 'done', harness: 'probe', task: { in: 'Original task' }, depends_on: [], questions: [], turns: [], output: 'done' };
      window.resetStore({
        runId: 'run-a', sel: ['done-node'], flow: { name: 'fixture', tasks: [{ id: 'done-node', harness: 'probe', in: 'Original task' }] },
        snap: { status: 'done', nodes: { 'done-node': n } },
      });
    });
    await page.locator('.turn.role-human').hover();
    await page.locator('.turn-actions .turn-act').first().click();
    await page.getByRole('button', { name: 'Rerun with new task' }).waitFor();
    assert.equal(await page.getByRole('button', { name: 'Rerun with new task' }).count(), 1);
    assert.equal(await page.getByRole('button', { name: 'Continue with new task' }).count(), 1);
    await context.close();
  }

  // ── A9: generated UTF-8 exports, real run files, retry, selection reset
  // and explicit empty state.
  {
    artifactMode = 'ok';
    const context = await browser.newContext({ viewport: { width: 430, height: 850 } });
    const page = await staticPage(context);
    await installNodeHarness(page);
    await page.evaluate(() => {
      window.createdBlobs = [];
      window.revokedUrls = [];
      URL.createObjectURL = (blob) => { window.createdBlobs.push(blob); return 'blob:fixture-' + window.createdBlobs.length; };
      URL.revokeObjectURL = (url) => { window.revokedUrls.push(url); };
      const peer = {
        id: 'peer', status: 'failed', harness: 'probe', task: { in: 'Проверь кириллицу' }, depends_on: [], questions: [],
        output: '# Отчёт\n\nГотово.', stderr: 'ошибка запуска',
        review_verdict: { verdict: 'changes_requested', target: 'impl', round: 3, summary: 'Нужны правки', findings: ['Исправить'] },
        turns: [{ role: 'human', text: 'Проверь кириллицу' }, { role: 'agent', text: 'Ответ агента' }],
      };
      const empty = { id: 'empty', status: 'pending', harness: 'probe', task: { in: 'Nothing yet' }, depends_on: [], questions: [], turns: [] };
      window.resetStore({
        runId: 'run-a', sel: ['peer'],
        flow: { name: 'fixture', tasks: [{ id: 'peer', harness: 'probe', in: 'Проверь кириллицу' }, { id: 'empty', harness: 'probe', in: 'Nothing yet' }] },
        snap: { status: 'running', nodes: { peer, empty } },
      });
    });
    await page.getByRole('button', { name: 'Artifacts' }).click();
    await page.waitForSelector('.za-files');
    await page.waitForTimeout(120);
    assert.match(await page.locator('.za-files').innerText(), /text exports/i);
    assert.match(await page.locator('.za-files').innerText(), /run files/i);
    for (const name of ['peer-output.md', 'review.md', 'conversation.md', 'stderr.txt', 'err.txt', 'result.patch']) {
      assert.ok((await page.locator('.za-files').innerText()).includes(name), name);
    }

    await page.getByText('conversation.md').click();
    assert.ok((await page.locator('.z-drawer').innerText()).includes('Ответ агента'));
    await page.locator('.za-download').click();
    await page.waitForTimeout(1100);
    const blobText = await page.evaluate(() => window.createdBlobs[0].text());
    assert.ok(blobText.includes('Проверь кириллицу'));
    assert.ok(blobText.includes('Ответ агента'));
    assert.deepEqual(await page.evaluate(() => window.revokedUrls), ['blob:fixture-1']);

    // Changing nodes closes the selected file and an empty node explains itself.
    await page.keyboard.press('Escape');
    await page.evaluate(() => window.store.set({ sel: ['empty'] }));
    await page.waitForTimeout(160);
    assert.equal(await page.locator('.z-drawer').count(), 0);
    await page.getByRole('button', { name: 'Artifacts' }).click();
    await page.waitForSelector('.za-files');
    assert.ok((await page.locator('.za-files').innerText()).includes('No artifacts yet'));

    // Server scan failure is retryable; retry then shows the real run file.
    artifactMode = 'error';
    await page.evaluate(() => window.store.set({ sel: ['peer'] }));
    await page.getByRole('button', { name: 'Artifacts' }).click();
    await page.waitForSelector('.za-error');
    artifactMode = 'ok';
    await page.locator('.za-error').getByRole('button', { name: 'Retry' }).click();
    await page.waitForFunction(() => document.body.innerText.includes('result.patch'));
    await page.getByText('err.txt', { exact: true }).click();
    const download = page.locator('a.za-download');
    assert.equal(await download.getAttribute('download'), 'err.txt');
    assert.ok((await download.getAttribute('href')).includes('path=tasks%2Fpeer%2Fr0%2Ferr.txt'));
    await page.waitForFunction(() => document.body.innerText.includes('диагностика кириллицей'));
    await context.close();
  }

  // ── A10: Planner welcome/history/model/drafts, exactly-once proposal
  // actions, graph transition and dialog keyboard behavior.
  {
    const context = await browser.newContext({ viewport: { width: 430, height: 850 } });
    const page = await staticPage(context);
    await installPlannerHarness(page);
    await captureApi(page);
    await page.evaluate(() => {
      window.resetStore({
        chat: null,
        runs: [{ run_id: 'chat-1', chat_title: 'Old planning chat' }],
        fleet: [{ harness: 'probe', model: 'planner-one' }, { harness: 'probe', model: 'planner-two' }],
        harnesses: [{ id: 'probe', is_agent: true, supports_model: true, supports_resume: true }],
        plannerPick: { harness: 'probe', model: 'planner-one' },
      });
    });
    assert.ok((await page.locator('.z-welcome').innerText()).includes('What’s the plan?'));
    assert.equal(await page.locator('#planner-model').inputValue(), '0');
    await page.locator('#planner-model').selectOption('1');
    await page.locator('.planner-compose textarea').fill('new-chat draft');
    await page.getByLabel('Chat history').click();
    assert.ok((await page.locator('.z-drawer').innerText()).includes('Old planning chat'));

    // Modal Tab remains inside while open, Escape closes it and focus is usable again.
    for (let i = 0; i < 5; i++) await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => !!document.querySelector('.z-drawer')?.contains(document.activeElement)), true);
    await page.keyboard.press('Escape');
    await page.locator('.z-drawer').waitFor({ state: 'detached' });
    await page.getByLabel('Chat history').click();
    await page.getByText('Old planning chat').click();
    assert.equal(await page.locator('.planner-compose textarea').inputValue(), '');
    await page.locator('.planner-compose textarea').fill('old-chat draft');
    await page.getByLabel('Chat history').click();
    await page.getByText('New chat').click();
    assert.equal(await page.locator('.planner-compose textarea').inputValue(), 'new-chat draft');

    // Sending a new chat uses the selected model once; text typed meanwhile migrates to the created chat.
    await page.locator('.planner-send').click({ clickCount: 2 });
    await page.waitForTimeout(100);
    const chatPosts = await page.evaluate(() => window.apiCalls.filter((c) => c.url === '/api/chats'));
    assert.equal(chatPosts.length, 1, JSON.stringify(chatPosts));
    assert.equal(chatPosts[0].body.harness, 'probe');
    assert.equal(chatPosts[0].body.model, 'planner-two');
    assert.equal(await page.evaluate(() => window.store.S.chat), 'chat-new');

    const proposal = {
      hash: 'approved-hash', valid: true, errors: [], warnings: [], status: 'proposed', turn: 1,
      spec: { name: 'proposed', tasks: [{ id: 'implement', harness: 'probe', model: 'planner-two', in: 'Implement', depends_on: [] }] },
      preview: [{ id: 'implement', harness: 'probe', model: 'planner-two', depends_on: [] }],
    };
    const installProposal = async (extra = {}) => {
      await page.evaluate(({ proposal, extra }) => {
        const p = { ...proposal, ...extra };
        window.proposalBefore = JSON.stringify(p);
        window.resetStore({
          chat: 'chat-1', right: 'planner', runId: null, flow: { name: 'canvas', tasks: [] }, pos: {}, drafts: {},
          runs: [{ run_id: 'chat-1', chat_title: 'Old planning chat' }],
          chatSnap: { nodes: { chat: { id: 'chat', status: 'waiting', harness: 'probe', model: 'planner-two' } } },
          details: { 'chat-1\0chat': { turns: [
            { role: 'human', text: 'Plan it', ts: 1 },
            { role: 'agent', text: 'Here is the graph.', ts: 2 },
          ], output: '', stderr: '', proposal: p } },
          fleet: [{ harness: 'probe', model: 'planner-two' }],
          harnesses: [{ id: 'probe', is_agent: true, supports_model: true, supports_resume: true }],
        });
        window.apiCalls = [];
      }, { proposal, extra });
    };

    await installProposal();
    const specBefore = JSON.stringify(proposal.spec);
    await page.getByRole('button', { name: 'Place on canvas' }).click({ clickCount: 2 });
    await page.waitForTimeout(160);
    const placeCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.endsWith('/place-proposal')));
    assert.equal(placeCalls.length, 1, JSON.stringify(placeCalls));
    assert.equal(placeCalls[0].body.hash, 'approved-hash');
    assert.equal(await page.getByRole('button', { name: 'Placed' }).isDisabled(), true);
    assert.equal(JSON.stringify(proposal.spec), specBefore);
    assert.equal(await page.evaluate(() => window.store.S.flow.tasks.length), 1);
    assert.equal(await page.evaluate(() => window.proposalBefore), JSON.stringify({ ...proposal }));

    await installProposal();
    await page.getByRole('button', { name: 'Run as new run' }).click({ clickCount: 2 });
    await page.waitForTimeout(180);
    const runCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.endsWith('/run-proposal')));
    assert.equal(runCalls.length, 1, JSON.stringify(runCalls));
    assert.equal(runCalls[0].body.hash, 'approved-hash');
    assert.equal(runCalls[0].body.flow.tasks[0].in, 'Implement');
    assert.equal(await page.evaluate(() => window.store.S.runId), 'new-run');

    await installProposal({ valid: false, errors: ['Missing setup.'] });
    await page.getByRole('button', { name: 'Ask planner to fix' }).click();
    await page.waitForTimeout(120);
    const repairCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.endsWith('/answer') || c.url.endsWith('/steer')));
    assert.equal(repairCalls.length, 1, JSON.stringify(repairCalls));
    assert.ok(repairCalls[0].body.text.includes('Missing setup.'));
    assert.equal(await page.getByLabel('Configure fleet').count(), 0, 'existing chats show their model rather than the new-chat fleet picker');

    // New-chat state keeps the fleet entry point visible.
    await page.evaluate(() => window.store.set({ chat: null, chatSnap: null }));
    assert.equal(await page.getByLabel('Configure fleet').count(), 1);
    await context.close();
  }

  console.log('dialogue desktop browser checks passed');
} finally {
  await browser.close();
}
