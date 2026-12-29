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
    if (path.endsWith('.js') || path === '/styles.css' || path.startsWith('/brand/')) {
      return route.fulfill({ path: fileURLToPath(new URL('.' + path, import.meta.url)) });
    }
    if (path === '/api/auth/status') return route.fulfill({ contentType: 'application/json', body: '{"enabled":false,"authenticated":true}' });
    if (path === '/api/harnesses') return route.fulfill({ contentType: 'application/json', body: JSON.stringify([
      { id: 'probe', is_agent: true, supports_model: true, supports_resume: true },
      { id: 'alt', is_agent: true, supports_model: true, supports_resume: true },
      { id: 'plain', is_agent: true, supports_model: false, supports_resume: false },
    ]) });
    if (path === '/api/fleet') return route.fulfill({ contentType: 'application/json', body: JSON.stringify({
      models: [{ harness: 'probe', model: 'planner-one' }, { harness: 'alt', model: 'alt-fast' }],
      huskies: [], builtin_huskies: [],
    }) });
    if (path === '/api/settings') return route.fulfill({ contentType: 'application/json', body: JSON.stringify({ default_cwd: '/project' }) });
    if (path === '/api/runs') return route.fulfill({ contentType: 'application/json', body: '[]' });
    if (path === '/api/flows') return route.fulfill({ contentType: 'application/json', body: '[]' });
    if (path === '/api/version') return route.fulfill({ contentType: 'application/json', body: JSON.stringify({ version: '0.0.0', phase: 'idle' }) });
    if (path.endsWith('/harnesses/alt/models')) {
      return route.fulfill({ contentType: 'application/json', body: JSON.stringify({ default: 'alt-default', models: ['alt-default', 'alt-deep'] }) });
    }
    if (path.endsWith('/harnesses/probe/models')) {
      return route.fulfill({ contentType: 'application/json', body: JSON.stringify({ default: 'planner-one', models: ['planner-one', 'planner-two'] }) });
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

// The sheet installs its Escape handler in an effect after first paint; a
// keypress that lands before that is dropped. Keyboard dismissal is promised
// together with initial focus, so wait for focus to reach the sheet.
// Effects (key handlers, focus restore) run after paint; give them a frame
// before driving the keyboard, so a slow headless frame cannot drop a key.
async function settleFrames(page) {
  await page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
}

async function sheetOwnsKeyboard(page) {
  await page.waitForFunction(() => !!document.activeElement?.closest?.('.node-sheet'));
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
      if (text.endsWith('/harnesses/alt/models')) {
        return new Response(JSON.stringify({ default: 'alt-default', models: ['alt-default', 'alt-deep'] }));
      }
      if (text.endsWith('/harnesses/probe/models')) {
        return new Response(JSON.stringify({ default: 'planner-one', models: ['planner-one', 'planner-two'] }));
      }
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

    // Desktop node chat matches mobile visual language: right-aligned soft pill
    // human bubbles with hidden role/ts, borderless turns, zero turn-body left indent, dark color-scheme.
    const nodeChatStyle = await page.evaluate(() => {
      const app = document.querySelector('.app.desktop');
      const log = document.querySelector('.np-log');
      const human = document.querySelector('.turn.role-human');
      const agent = document.querySelector('.turn.role-agent');
      const lb = log.getBoundingClientRect(), hb = human.getBoundingClientRect();
      return {
        colorScheme: getComputedStyle(app).colorScheme,
        agentBorderBottom: getComputedStyle(agent).borderBottomWidth,
        agentBodyPadLeft: getComputedStyle(agent.querySelector('.turn-body') || agent.querySelector('.turn-fold')).paddingLeft,
        humanRadius: getComputedStyle(human).borderRadius,
        humanBg: getComputedStyle(human).backgroundColor,
        humanRoleDisplay: getComputedStyle(human.querySelector('.turn-role')).display,
        humanTsDisplay: getComputedStyle(human.querySelector('.turn-ts')).display,
        humanRightGap: lb.right - hb.right,
        humanWidth: hb.width,
        logWidth: lb.width,
      };
    });
    assert.equal(nodeChatStyle.colorScheme, 'dark');
    assert.equal(nodeChatStyle.agentBorderBottom, '0px');
    assert.equal(nodeChatStyle.agentBodyPadLeft, '0px');
    assert.equal(nodeChatStyle.humanRadius, '18px');
    assert.equal(nodeChatStyle.humanBg, 'rgb(41, 41, 47)');
    assert.equal(nodeChatStyle.humanRoleDisplay, 'none');
    assert.equal(nodeChatStyle.humanTsDisplay, 'none');
    assert.ok(nodeChatStyle.humanRightGap >= 14 && nodeChatStyle.humanRightGap <= 24, JSON.stringify(nodeChatStyle));
    assert.ok(nodeChatStyle.humanWidth < nodeChatStyle.logWidth * 0.85, JSON.stringify(nodeChatStyle));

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
    await sheetOwnsKeyboard(page);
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
    await sheetOwnsKeyboard(page);
    assert.equal(await page.locator('.node-sheet .btn').first().isEnabled(), false);
    assert.ok((await page.locator('.node-sheet').innerText()).includes('unlock'));

    // Editing a completed task makes restart and continuation explicit.
    await page.keyboard.press('Escape');
    await page.locator('.node-sheet').waitFor({ state: 'detached' });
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
    await page.waitForFunction(() => window.revokedUrls.length === 1);
    const blobText = await page.evaluate(() => window.createdBlobs[0].text());
    assert.ok(blobText.includes('Проверь кириллицу'));
    assert.ok(blobText.includes('Ответ агента'));
    assert.deepEqual(await page.evaluate(() => window.revokedUrls), ['blob:fixture-1']);

    // Changing nodes closes the selected file and an empty node explains itself.
    // Escape closes the native dialog on its own `cancel` event: let that
    // land before the selection change, or the two updates interleave.
    await page.keyboard.press('Escape');
    await page.locator('.z-drawer').waitFor({ state: 'detached' });
    await page.evaluate(() => window.store.set({ sel: ['empty'] }));
    await page.waitForFunction(() => !document.querySelector('.z-drawer'));
    assert.equal(await page.locator('.z-drawer').count(), 0);
    await page.getByRole('button', { name: 'Artifacts' }).click();
    await page.waitForSelector('.za-files');
    await page.waitForFunction(() => document.querySelector('.za-files')?.textContent.includes('No artifacts yet'));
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
        fleet: [
          { harness: 'probe', model: 'planner-one' },
          { harness: 'probe', model: 'planner-two' },
          { harness: 'alt', model: 'alpha-deep' },
          ...Array.from({ length: 21 }, (_, i) => ({ harness: 'probe', model: `planner-${String(i + 3).padStart(2, '0')}` })),
        ],
        harnesses: [
          { id: 'probe', is_agent: true, supports_model: true, supports_resume: true },
          { id: 'alt', is_agent: true, supports_model: true, supports_resume: true },
        ],
        plannerPick: { harness: 'probe', model: 'planner-one' },
      });
    });
    assert.ok((await page.locator('.z-welcome').innerText()).includes('What’s the plan?'));
    assert.equal(await page.locator('.planner-fleet').count(), 0, 'planner-fleet icon is removed');
    assert.equal(await page.getByLabel('Configure fleet').count(), 0, 'Configure fleet button is removed');

    // Desktop planner model picker is a custom dark listbox dropdown (not native <select>).
    const modelBtn = page.locator('#planner-model');
    assert.equal(await modelBtn.evaluate((el) => el.tagName), 'BUTTON');
    assert.equal(await modelBtn.getAttribute('aria-haspopup'), 'listbox');
    assert.equal(await modelBtn.getAttribute('aria-expanded'), 'false');
    assert.ok((await modelBtn.innerText()).includes('probe · planner-one'));
    await modelBtn.click();
    const listbox = page.getByRole('listbox', { name: 'Planner models' });
    await listbox.waitFor();
    assert.equal(await modelBtn.getAttribute('aria-expanded'), 'true');
    assert.equal(await listbox.getByRole('option').first().getAttribute('aria-selected'), 'true');
    // Escape closes the dropdown and returns focus to the trigger.
    await page.keyboard.press('Escape');
    await listbox.waitFor({ state: 'detached' });
    assert.equal(await page.evaluate(() => document.activeElement?.id), 'planner-model');
    // Click outside also closes it.
    await modelBtn.click();
    await listbox.waitFor();
    await page.locator('.z-welcome h1').click();
    await listbox.waitFor({ state: 'detached' });
    // Keyboard navigation scrolls the active option into view across an overflowing fleet,
    // typeahead jumps by model/harness prefix, and ArrowDown + Enter still picks the second model.
    await modelBtn.focus();
    await page.keyboard.press('ArrowDown');
    await listbox.waitFor();
    const overflowBefore = await listbox.evaluate((el) => ({ scrollHeight: el.scrollHeight, clientHeight: el.clientHeight, options: el.querySelectorAll('[role="option"]').length }));
    assert.equal(overflowBefore.options, 24);
    assert.ok(overflowBefore.scrollHeight > overflowBefore.clientHeight + 80, JSON.stringify(overflowBefore));
    await page.keyboard.press('End');
    await page.waitForFunction(() => {
      const list = document.querySelector('#planner-model-listbox');
      const active = list?.querySelector('.z-model-opt.active');
      if (!list || !active || list.scrollTop <= 0) return false;
      const lr = list.getBoundingClientRect(), ar = active.getBoundingClientRect();
      return active.id === 'planner-model-opt-23' && ar.top >= lr.top - 1 && ar.bottom <= lr.bottom + 1;
    });
    await page.keyboard.press('a');
    await page.waitForFunction(() => {
      const list = document.querySelector('#planner-model-listbox');
      const active = list?.querySelector('.z-model-opt.active');
      if (!list || !active) return false;
      const lr = list.getBoundingClientRect(), ar = active.getBoundingClientRect();
      return active.textContent.includes('alpha-deep') && ar.top >= lr.top - 1 && ar.bottom <= lr.bottom + 1;
    });
    await page.keyboard.press('Home');
    await page.waitForFunction(() => {
      const list = document.querySelector('#planner-model-listbox');
      const active = list?.querySelector('.z-model-opt.active');
      if (!list || !active) return false;
      const lr = list.getBoundingClientRect(), ar = active.getBoundingClientRect();
      return active.id === 'planner-model-opt-0' && list.scrollTop < 20 && ar.top >= lr.top - 1 && ar.bottom <= lr.bottom + 1;
    });
    await settleFrames(page);
    await page.keyboard.press('ArrowDown');
    await page.keyboard.press('Enter');
    await listbox.waitFor({ state: 'detached' });
    assert.ok((await modelBtn.innerText()).includes('probe · planner-two'));

    // Tab closes the menu and lands on the next composer control instead of the document start.
    await page.locator('.planner-compose textarea').fill('new-chat draft');
    await modelBtn.click();
    await listbox.waitFor();
    await settleFrames(page);
    await page.keyboard.press('Tab');
    await listbox.waitFor({ state: 'detached' });
    await page.waitForFunction(() => document.activeElement?.classList.contains('planner-send'));
    assert.equal(await page.evaluate(() => document.activeElement?.classList.contains('planner-send')), true);
    await page.getByLabel('Chat history').click();
    assert.ok((await page.locator('.z-drawer').innerText()).includes('Old planning chat'));

    // Modal Tab remains inside while open, Escape closes it and focus is usable again.
    await page.waitForFunction(() => !!document.querySelector('.z-drawer')?.contains(document.activeElement));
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
      spec: {
        name: 'proposed',
        tasks: [
          { id: 'implement', harness: 'probe', model: 'planner-two', in: 'Implement', depends_on: [] },
          { id: 'check', harness: 'probe', model: 'planner-two', in: 'Verify', depends_on: ['implement'] },
        ],
      },
      preview: [
        { id: 'implement', harness: 'probe', model: 'planner-two', depends_on: [] },
        { id: 'check', harness: 'probe', model: 'planner-two', depends_on: ['implement'] },
      ],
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
          fleet: [
            { harness: 'probe', model: 'planner-two' },
            { harness: 'alt', model: 'alt-fast' },
          ],
          harnesses: [
            { id: 'probe', is_agent: true, supports_model: true, supports_resume: true },
            { id: 'alt', is_agent: true, supports_model: true, supports_resume: true },
            { id: 'plain', is_agent: true, supports_model: false, supports_resume: false },
          ],
          models: {},
          proposalEdits: null,
        });
        window.apiCalls = [];
      }, { proposal, extra });
    };

    await installProposal();

    // Verify unified desktop planner chat styling: right human bubble, hidden model-tag, Polaris glyph, rounded proposal card.
    const plannerStyle = await page.evaluate(() => {
      const log = document.querySelector('.planner-log');
      const human = log.querySelector('.turn.role-human');
      const plannerTurn = log.querySelector('.turn.role-planner');
      const modelTag = plannerTurn.querySelector('.model-tag');
      const glyph = plannerTurn.querySelector('.role-glyph');
      const prop = log.querySelector('.prop');
      const lb = log.getBoundingClientRect(), hb = human.getBoundingClientRect();
      return {
        humanRadius: getComputedStyle(human).borderRadius,
        humanBg: getComputedStyle(human).backgroundColor,
        humanRightGap: lb.right - hb.right,
        humanWidth: hb.width,
        plannerBorderBottom: getComputedStyle(plannerTurn).borderBottomWidth,
        plannerBodyPadLeft: getComputedStyle(plannerTurn.querySelector('.turn-body')).paddingLeft,
        modelTagDisplay: getComputedStyle(modelTag).display,
        glyphBg: getComputedStyle(glyph).backgroundImage,
        propRadius: getComputedStyle(prop).borderRadius,
      };
    });
    assert.equal(plannerStyle.humanRadius, '18px');
    assert.equal(plannerStyle.humanBg, 'rgb(41, 41, 47)');
    assert.ok(plannerStyle.humanRightGap >= 14 && plannerStyle.humanRightGap <= 24, JSON.stringify(plannerStyle));
    assert.equal(plannerStyle.plannerBorderBottom, '0px');
    assert.equal(plannerStyle.plannerBodyPadLeft, '0px');
    assert.equal(plannerStyle.modelTagDisplay, 'none');
    assert.ok(plannerStyle.glyphBg.includes('planner.svg'), plannerStyle.glyphBg);
    assert.equal(plannerStyle.propRadius, '16px');

    // Inline edit harness & model in PlannerProposal: pick 'alt' + loaded model 'alt-deep' for implement,
    // and pick 'plain' (supports_model: false) for check so model is cleared. In a short scrollable
    // planner log the fixed popover stays inside the visible log bounds instead of clipping.
    await page.setViewportSize({ width: 430, height: 470 });
    await page.locator('.planner-log').evaluate((el) => { el.scrollTop = el.scrollHeight; el.dispatchEvent(new Event('scroll')); });
    await page.getByRole('button', { name: 'Change harness and model for implement' }).click();
    const pop1 = page.getByRole('dialog', { name: 'Choose harness and model for implement' });
    await pop1.waitFor();
    await page.waitForFunction(() => {
      const pop = document.querySelector('.prop-agent-pop');
      const host = pop?.closest('.np-body');
      if (!pop || !host || getComputedStyle(pop).visibility === 'hidden') return false;
      const pr = pop.getBoundingClientRect(), hr = host.getBoundingClientRect();
      return pr.top >= hr.top - 1 && pr.bottom <= hr.bottom + 1 && pr.left >= 0 && pr.right <= innerWidth + 1;
    });
    const popLayout = await pop1.evaluate((pop) => {
      const host = pop.closest('.np-body');
      const pr = pop.getBoundingClientRect(), hr = host.getBoundingClientRect();
      return { position: getComputedStyle(pop).position, top: pr.top, bottom: pr.bottom, hostTop: hr.top, hostBottom: hr.bottom };
    });
    assert.equal(popLayout.position, 'fixed');
    await page.locator('.planner-log').evaluate((el) => { el.scrollTop = Math.max(0, el.scrollTop - 72); el.dispatchEvent(new Event('scroll')); });
    await page.waitForFunction(() => {
      const pop = document.querySelector('.prop-agent-pop');
      const host = pop?.closest('.np-body');
      if (!pop || !host) return false;
      const pr = pop.getBoundingClientRect(), hr = host.getBoundingClientRect();
      return pr.top >= hr.top - 1 && pr.bottom <= hr.bottom + 1;
    });
    await pop1.getByRole('button', { name: 'alt', exact: true }).click();
    await pop1.getByRole('option', { name: 'alt-deep' }).waitFor();
    await pop1.getByRole('option', { name: 'alt-deep' }).click();
    await pop1.waitFor({ state: 'detached' });
    assert.ok((await page.getByRole('button', { name: 'Change harness and model for implement' }).innerText()).includes('alt · alt-deep'));

    await page.getByRole('button', { name: 'Change harness and model for check' }).click();
    const pop2 = page.getByRole('dialog', { name: 'Choose harness and model for check' });
    await pop2.waitFor();
    await pop2.getByRole('button', { name: 'plain', exact: true }).click();
    assert.ok((await pop2.innerText()).includes('per-run model not supported'));
    await page.keyboard.press('Escape');
    await pop2.waitFor({ state: 'detached' });
    assert.equal((await page.getByRole('button', { name: 'Change harness and model for check' }).innerText()).trim(), 'plain');
    await page.setViewportSize({ width: 430, height: 850 });

    // Place on canvas receives the inline-edited harness/model values without mutating proposal.spec.
    const specBefore = JSON.stringify(proposal.spec);
    await page.getByRole('button', { name: 'Place on canvas' }).click({ clickCount: 2 });
    await page.waitForTimeout(160);
    const placeCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.endsWith('/place-proposal')));
    assert.equal(placeCalls.length, 1, JSON.stringify(placeCalls));
    assert.equal(placeCalls[0].body.hash, 'approved-hash');
    assert.equal(await page.getByRole('button', { name: 'Placed' }).isDisabled(), true);
    assert.equal(await page.locator('.prop-agent-btn').count(), 0, 'inline harness/model editing locks after placement');
    assert.ok((await page.locator('.prop-edit-note').innerText()).includes('editing is locked'));
    assert.equal(JSON.stringify(proposal.spec), specBefore);
    const placedTasks = await page.evaluate(() => window.store.S.flow.tasks.map((t) => ({ id: t.id, harness: t.harness, model: t.model ?? null })));
    assert.deepEqual(placedTasks, [
      { id: 'implement', harness: 'alt', model: 'alt-deep' },
      { id: 'check', harness: 'plain', model: null },
    ]);
    assert.equal(await page.evaluate(() => window.proposalBefore), JSON.stringify({ ...proposal }));

    // Edit via Fleet quick-pick and verify Run as new run submits the edited flow with original hash.
    await installProposal();
    await page.getByRole('button', { name: 'Change harness and model for implement' }).click();
    const popFleet = page.getByRole('dialog', { name: 'Choose harness and model for implement' });
    await popFleet.waitFor();
    await popFleet.locator('.prop-agent-fleet .prop-agent-opt', { hasText: 'alt-fast' }).click();
    await popFleet.waitFor({ state: 'detached' });
    await page.getByRole('button', { name: 'Run as new run' }).click({ clickCount: 2 });
    await page.waitForTimeout(180);
    const runCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.endsWith('/run-proposal')));
    assert.equal(runCalls.length, 1, JSON.stringify(runCalls));
    assert.equal(runCalls[0].body.hash, 'approved-hash');
    assert.equal(runCalls[0].body.flow.tasks[0].harness, 'alt');
    assert.equal(runCalls[0].body.flow.tasks[0].model, 'alt-fast');
    assert.equal(runCalls[0].body.flow.tasks[0].in, 'Implement');
    assert.equal(await page.evaluate(() => window.store.S.runId), 'new-run');

    // Changing to a proposal with a different hash must not leak overrides from the old hash.
    await installProposal();
    await page.getByRole('button', { name: 'Change harness and model for implement' }).click();
    await page.getByRole('dialog', { name: 'Choose harness and model for implement' }).locator('.prop-agent-fleet .prop-agent-opt', { hasText: 'alt-fast' }).click();
    assert.ok((await page.getByRole('button', { name: 'Change harness and model for implement' }).innerText()).includes('alt · alt-fast'));
    await page.evaluate(({ proposal }) => {
      const nextP = { ...proposal, hash: 'second-hash' };
      const s = window.store.S;
      window.store.set({ details: { ...s.details, 'chat-1\0chat': { ...s.details['chat-1\0chat'], proposal: nextP } } });
    }, { proposal });
    assert.ok((await page.getByRole('button', { name: 'Change harness and model for implement' }).innerText()).includes('probe · planner-two'));

    // Invalid proposals cannot be inline-edited, and Repair still works.
    await installProposal({ valid: false, errors: ['Missing setup.'] });
    assert.equal(await page.locator('.prop-agent-btn').count(), 0);
    await page.getByRole('button', { name: 'Ask planner to fix' }).click();
    await page.waitForTimeout(120);
    const repairCalls = await page.evaluate(() => window.apiCalls.filter((c) => c.url.endsWith('/answer') || c.url.endsWith('/steer')));
    assert.equal(repairCalls.length, 1, JSON.stringify(repairCalls));
    assert.ok(repairCalls[0].body.text.includes('Missing setup.'));
    assert.equal(await page.locator('.planner-fleet').count(), 0);

    // New-chat state still has no .planner-fleet icon.
    await page.evaluate(() => window.store.set({ chat: null, chatSnap: null }));
    assert.equal(await page.locator('.planner-fleet').count(), 0);
    await context.close();
  }

  // ── A11: Option A desktop shell navigation split (left rail vs RunHeader right drawers)
  {
    const context = await browser.newContext({ viewport: { width: 1364, height: 850 } });
    const page = await staticPage(context);
    await page.evaluate(async () => {
      window.EventSource = class {
        constructor() {}
        addEventListener() {}
        close() {}
        set onerror(_) {}
      };
      await import('/app.js');
    });
    await page.locator('.d-rail').waitFor();
    await page.waitForTimeout(80);

    // Left rail contains Teams, Pipelines, Research, Fleet, Artifacts (+ Logs, ⌘K in subnav); Planner & Inbox live in RunHeader.
    const railLabels = await page.locator('.d-rail .d-nav button').allInnerTexts();
    assert.deepEqual(railLabels.map((t) => t.trim()), ['Teams', 'Pipelines', 'Research', 'Fleet', 'Artifacts']);
    const subnavLabels = await page.locator('.d-rail .d-subnav button').allInnerTexts();
    assert.deepEqual(subnavLabels.map((t) => t.trim()), ['Logs', '⌘K']);
    assert.equal(await page.locator('.d-rail').getByRole('button', { name: /Planner|Inbox/ }).count(), 0);

    const headDrawers = page.locator('.d-head-actions .d-head-drawers');
    const plannerBtn = headDrawers.getByRole('button', { name: /Planner/ });
    const inboxBtn = headDrawers.getByRole('button', { name: /Inbox/ });
    assert.equal(await plannerBtn.count(), 1);
    assert.equal(await inboxBtn.count(), 1);

    // Seed an active proposal + urgent question to verify header indicators and separator.
    await page.evaluate(async () => {
      const store = await import('/store.js');
      store.set({
        runId: 'r1',
        flow: { name: 'demo-run', tasks: [{ id: 'a', harness: 'probe', in: 'do' }] },
        snap: {
          status: 'running', created_at: 100, updated_at: 120,
          nodes: { a: { id: 'a', status: 'waiting', harness: 'probe', questions: [{ id: 'q1', text: 'Proceed?' }] } },
        },
        chat: 'chat-1',
        chatSnap: { nodes: { chat: { id: 'chat', status: 'waiting', proposal_meta: { hash: 'h1', status: 'proposed', valid: true, placed_at: null } } } },
        details: { 'chat-1\0chat': { proposal: { hash: 'h1', status: 'proposed', valid: true, placed_at: null, spec: { name: 'p', tasks: [{ id: 'x', harness: 'probe', in: 'go' }] } } } },
      });
    });
    assert.equal(await plannerBtn.locator('.d-nav-dot').count(), 1);
    assert.equal(await inboxBtn.locator('.d-nav-badge.hot').innerText(), '1');
    assert.equal(await page.locator('.d-head-actions .d-head-sep').count(), 1);

    // Opening Planner or Inbox on the right must NOT drop active state in the left rail.
    const pipelinesBtn = page.locator('.d-rail .d-nav button', { hasText: 'Pipelines' });
    const teamsBtn = page.locator('.d-rail .d-nav button', { hasText: 'Teams' });
    const researchBtn = page.locator('.d-rail .d-nav button', { hasText: 'Research' });
    const fleetBtn = page.locator('.d-rail .d-nav button', { hasText: 'Fleet' });
    assert.equal(await pipelinesBtn.evaluate((el) => el.classList.contains('active')), true);
    await plannerBtn.click();
    assert.equal(await plannerBtn.getAttribute('aria-pressed'), 'true');
    assert.equal(await pipelinesBtn.evaluate((el) => el.classList.contains('active')), true, 'Pipelines stays active when Planner opens');
    await fleetBtn.click();
    assert.equal(await fleetBtn.evaluate((el) => el.classList.contains('active')), true);
    await inboxBtn.click();
    assert.equal(await inboxBtn.getAttribute('aria-pressed'), 'true');
    assert.equal(await fleetBtn.evaluate((el) => el.classList.contains('active')), true, 'Fleet stays active when Inbox opens');
    await teamsBtn.click();
    assert.equal(await teamsBtn.evaluate((el) => el.classList.contains('active')), true);
    await researchBtn.click();
    assert.equal(await researchBtn.evaluate((el) => el.classList.contains('active')), true);
    assert.match(await page.locator('.d-research-empty').innerText(), /zori derby --runs/);
    await pipelinesBtn.click();

    // Equal New Pipeline / New Crew rail buttons: identical primary styling and centered content at default, 200px min, and folded 68px.
    const checkCreatePair = async (phase) => {
      const pair = await page.evaluate(() => {
        const group = document.querySelector('.crew-new');
        const gs = getComputedStyle(group);
        return {
          gap: gs.gap,
          marginTop: gs.marginTop,
          marginBottom: gs.marginBottom,
          buttons: [...group.querySelectorAll('button')].map((btn) => {
            const cs = getComputedStyle(btn);
            const br = btn.getBoundingClientRect();
            const sr = btn.querySelector('svg').getBoundingClientRect();
            const sp = btn.querySelector('span');
            const tr = sp && getComputedStyle(sp).display !== 'none' ? sp.getBoundingClientRect() : null;
            const leftPad = sr.left - br.left;
            const rightPad = br.right - (tr ? tr.right : sr.right);
            return {
              label: btn.getAttribute('aria-label'),
              cls: btn.className,
              bg: cs.backgroundColor,
              color: cs.color,
              fontSize: cs.fontSize,
              fontWeight: cs.fontWeight,
              justifyContent: cs.justifyContent,
              w: br.width,
              h: br.height,
              overflows: btn.scrollWidth > btn.clientWidth,
              centerDeltaX: Math.abs(leftPad - rightPad),
              centerDeltaY: Math.abs((sr.top - br.top) - (br.bottom - sr.bottom)),
            };
          }),
        };
      });
      assert.equal(pair.gap, '8px', `${phase}: group gap 8px`);
      assert.equal(pair.marginTop, '2px', `${phase}: group margin-top`);
      assert.equal(pair.marginBottom, '14px', `${phase}: group margin-bottom`);
      assert.deepEqual(pair.buttons.map((b) => b.label), ['New Pipeline', 'New Crew']);
      const [pBtn, cBtn] = pair.buttons;
      assert.equal(pBtn.cls, 'd-primary d-create', `${phase}: pipeline primary class`);
      assert.equal(cBtn.cls, 'd-primary d-create', `${phase}: crew primary class`);
      assert.equal(pBtn.bg, cBtn.bg, `${phase}: matching background`);
      assert.equal(pBtn.color, cBtn.color, `${phase}: matching text color`);
      assert.equal(pBtn.fontSize, '13px', `${phase}: 13px label`);
      assert.equal(cBtn.fontSize, '13px', `${phase}: 13px label`);
      assert.equal(pBtn.justifyContent, 'center', `${phase}: pipeline centered`);
      assert.equal(cBtn.justifyContent, 'center', `${phase}: crew centered`);
      assert.equal(pBtn.h, 40, `${phase}: pipeline height 40`);
      assert.equal(cBtn.h, 40, `${phase}: crew height 40`);
      assert.ok(Math.abs(pBtn.w - cBtn.w) <= 0.5, `${phase}: equal button widths`);
      assert.equal(pBtn.overflows, false, `${phase}: pipeline fits without overflow`);
      assert.equal(cBtn.overflows, false, `${phase}: crew fits without overflow`);
      assert.ok(pBtn.centerDeltaX <= 1.5 && pBtn.centerDeltaY <= 1.5, `${phase}: pipeline centered geometrically`);
      assert.ok(cBtn.centerDeltaX <= 1.5 && cBtn.centerDeltaY <= 1.5, `${phase}: crew centered geometrically`);
    };
    await checkCreatePair('expanded default');
    await page.evaluate(() => document.querySelector('.app.desktop').style.setProperty('--rail', '200px'));
    await checkCreatePair('expanded 200px min');
    await page.evaluate(() => document.querySelector('.app.desktop').style.removeProperty('--rail'));

    // Collapsing the left rail leaves Planner & Inbox accessible in RunHeader.
    await page.getByRole('button', { name: 'Collapse sidebar' }).click();
    assert.equal(await page.locator('.d-rail.is-folded').count(), 1);
    await checkCreatePair('folded 68px');
    assert.equal(await plannerBtn.isVisible(), true);
    assert.equal(await inboxBtn.isVisible(), true);
    await plannerBtn.click();
    assert.equal(await page.locator('.planner-desktop').count(), 1);

    // Keyboard shortcuts Alt+9 (Inbox), Alt+8 (Planner), Alt+1 (Teams), Alt+2 (Pipelines), Alt+3 (Research), Ctrl+K (Palette) work.
    await page.keyboard.press('Alt+Digit9');
    assert.equal(await inboxBtn.getAttribute('aria-pressed'), 'true');
    await page.keyboard.press('Alt+Digit8');
    assert.equal(await plannerBtn.getAttribute('aria-pressed'), 'true');
    await page.keyboard.press('Alt+Digit1');
    assert.equal(await teamsBtn.evaluate((el) => el.classList.contains('active')), true);
    await page.keyboard.press('Alt+Digit3');
    assert.equal(await researchBtn.evaluate((el) => el.classList.contains('active')), true);
    await page.keyboard.press('Alt+Digit2');
    assert.equal(await pipelinesBtn.evaluate((el) => el.classList.contains('active')), true);
    await page.keyboard.press('Control+k');
    await page.locator('.picker.palette').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('.picker.palette').waitFor({ state: 'detached' });
    await context.close();
  }

  // ── A12: real modal keyboard ownership, overlay-inspector modal behavior,
  // and compact RunHeader layout with the full worst-case action set.
  {
    const context = await browser.newContext({ viewport: { width: 1364, height: 850 } });
    const page = await staticPage(context);
    await page.evaluate(async () => {
      window.EventSource = class {
        constructor() {}
        addEventListener() {}
        close() {}
        set onerror(_) {}
      };
      window.store = await import('/store.js');
      await import('/app.js');
    });
    await page.locator('.d-rail').waitFor();
    await page.waitForFunction(() => window.store.S.hostLoaded === true);

    // Native zymi owns Escape and shortcuts: they must not leak into canvas selection or palette state.
    await page.evaluate(() => window.store.set({ sel: ['a'], selEdge: ['a', 'b'], palette: null, right: null, left: 'fleet' }));
    await page.locator('.d-brand .z-lead').click();
    await page.locator('dialog.zymi').waitFor();
    await page.keyboard.press('Control+k');
    assert.equal(await page.evaluate(() => window.store.S.palette), null);
    assert.equal(await page.locator('dialog.zymi').count(), 1);
    await page.keyboard.press('Escape');
    await page.locator('dialog.zymi').waitFor({ state: 'detached' });
    assert.deepEqual(await page.evaluate(() => ({ sel: window.store.S.sel, selEdge: window.store.S.selEdge })), { sel: ['a'], selEdge: ['a', 'b'] });

    await page.setViewportSize({ width: 820, height: 850 });
    await page.waitForTimeout(80);
    // At overlay width the inspector is dialog-like: focus enters it, the background is inert,
    // global background shortcuts are suppressed, Escape closes it, and focus returns to Planner.
    const plannerToggle = page.locator('[data-panel-toggle="planner"]');
    await plannerToggle.click();
    await page.locator('.d-inspector.is-overlay').waitFor();
    assert.equal(await page.locator('.d-inspector.is-overlay').getAttribute('role'), 'dialog');
    assert.equal(await page.locator('.d-inspector.is-overlay').getAttribute('aria-modal'), 'true');
    await page.waitForFunction(() => document.querySelector('.d-inspector.is-overlay')?.contains(document.activeElement));
    assert.equal(await page.evaluate(() => document.querySelector('.d-main').inert), true);
    assert.equal(await page.evaluate(() => document.querySelector('.d-rail').inert), true);
    await page.keyboard.press('Control+k');
    assert.equal(await page.locator('.picker.palette').count(), 0);
    await page.keyboard.press('Alt+Digit1');
    assert.equal(await page.evaluate(() => window.store.S.left), 'fleet', 'left-rail shortcut is suppressed behind overlay');
    await page.keyboard.press('Escape');
    await page.locator('.d-inspector.is-overlay').waitFor({ state: 'detached' });
    assert.equal(await page.evaluate(() => window.store.S.right), null);
    assert.equal(await page.evaluate(() => document.querySelector('.d-main').inert), false);
    await page.waitForFunction(() => document.activeElement?.dataset?.panelToggle === 'planner');

    // Compact worst case: draft run action + rerun stale + Compare + Derby + Stop + Planner/Inbox.
    await page.evaluate(() => {
      const node = (id, status) => ({ id, status, harness: 'probe', questions: [], turns: [], depends_on: [] });
      window.store.set({
        runId: 'run-compact', right: 'planner', sel: [], focusCanvas: false, nodeTabRequest: null,
        flow: {
          name: 'compact-flow', tasks: [
            { id: 'stale-node', harness: 'probe', in: 'stale' },
            { id: 'live-node', harness: 'probe', in: 'live' },
            { id: 'cmp', harness: 'probe', in: 'compare', view: 'compare' },
            { id: 'derb', harness: 'probe', in: 'derby', view: 'derby' },
          ],
        },
        drafts: { 'draft-extra': { id: 'draft-extra', harness: 'probe', model: null, in: 'draft', x: 0, y: 0 } },
        snap: {
          status: 'running', flow_name: 'compact-flow', created_at: 100, updated_at: 130,
          nodes: {
            'stale-node': node('stale-node', 'stale'),
            'live-node': node('live-node', 'running'),
            cmp: node('cmp', 'done'),
            derb: node('derb', 'done'),
          },
        },
      });
    });
    const measureHeader = async (width) => {
      await page.setViewportSize({ width, height: 850 });
      await page.waitForTimeout(100);
      return page.evaluate(() => {
        const head = document.querySelector('.d-head');
        const info = document.querySelector('.d-head-info');
        const actions = document.querySelector('.d-head-actions');
        const buttons = [...actions.querySelectorAll('button')];
        const rows = new Set(buttons.map((el) => Math.round((el.getBoundingClientRect().top + el.getBoundingClientRect().bottom) / 2))).size;
        const plannerText = document.querySelector('.d-drawer-planner > span');
        return {
          width: innerWidth,
          headHeight: head.getBoundingClientRect().height,
          infoHeight: info.getBoundingClientRect().height,
          rows,
          headOverflow: head.scrollWidth - head.clientWidth,
          docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          plannerLabelVisible: getComputedStyle(plannerText).display !== 'none',
          overlay: !!document.querySelector('.d-inspector.is-overlay'),
          visibleActions: buttons.length,
          actionWidth: actions.getBoundingClientRect().width,
          infoWidth: info.getBoundingClientRect().width,
          mainWidth: document.querySelector('.d-main').getBoundingClientRect().width,
          buttons: buttons.map((el) => ({ cls: el.className, text: el.textContent.trim(), width: Math.round(el.getBoundingClientRect().width), top: Math.round(el.getBoundingClientRect().top) })),
          meta: (() => {
            const meta = document.querySelector('.d-meta');
            const title = document.querySelector('.d-title');
            return {
              titleHeight: title.getBoundingClientRect().height,
              metaHeight: meta.getBoundingClientRect().height,
              metaScrollWidth: meta.scrollWidth,
              metaClientWidth: meta.clientWidth,
              children: [...meta.children].map((el) => ({ cls: el.className, text: el.textContent.trim(), width: Math.round(el.getBoundingClientRect().width), top: Math.round(el.getBoundingClientRect().top) })),
            };
          })(),
        };
      });
    };
    for (const width of [1240, 1024]) {
      const metrics = await measureHeader(width);
      assert.equal(metrics.visibleActions, 7, JSON.stringify(metrics));
      assert.equal(metrics.rows, 1, JSON.stringify(metrics));
      assert.equal(metrics.plannerLabelVisible, false, JSON.stringify(metrics));
      assert.equal(metrics.overlay, false, JSON.stringify(metrics));
      assert.ok(metrics.headHeight <= 90, JSON.stringify(metrics));
      assert.ok(metrics.infoHeight <= 72, JSON.stringify(metrics));
      assert.ok(metrics.headOverflow <= 1 && metrics.docOverflow <= 1, JSON.stringify(metrics));
    }
    await context.close();
  }

  console.log('dialogue desktop browser checks passed');
} finally {
  await browser.close();
}
