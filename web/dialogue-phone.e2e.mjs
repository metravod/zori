// Opt-in Chromium regression for the phone dialogue redesign. It uses the
// production components and stylesheet against a static harness so layout,
// pointer-media behavior and overflow are measured rather than inferred.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

const { chromium } = await import(process.env.ZORI_PLAYWRIGHT_MODULE || 'playwright');
const browser = await chromium.launch({ executablePath: process.env.ZORI_CHROME, headless: true });
const longWord = 'supercalifragilisticexpialidocious-'.repeat(8);
const wideTable = '| artifact | explanation | owner | status |\n|---|---|---|---|\n' + Array(2).fill('| a-very-long-artifact-name-that-cannot-fit | evidence with a long unbroken supervisorcalifragilistic token | implement-dialogue | verified |').join('\n');
const longTurn = `Investigating the dialogue redesign.\n\n${'Tool output line with detail.\n'.repeat(38)}\n\n${wideTable}`;
const proposal = {
  hash: 'hash1', valid: true, errors: [], warnings: [], status: 'proposed', turn: 28, ts: 4,
  spec: { name: 'proposed', tasks: [{ id: 'implement-a-very-long-node-name', harness: 'probe', model: 'test', depends_on: [] }] },
  preview: [
    { id: 'implement-a-very-long-node-name', harness: 'probe', model: 'test', depends_on: [] },
    { id: 'verify', harness: 'probe', model: 'test', depends_on: ['implement-a-very-long-node-name'] },
  ],
};

async function staticPage(context) {
  const page = await context.newPage();
  await page.route('http://dialogue.test/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/') {
      return route.fulfill({ contentType: 'text/html', body: `<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
        <link rel="stylesheet" href="/styles.css"><div id="panel"></div>` });
    }
    if (path.endsWith('.js') || path === '/styles.css') {
      return route.fulfill({ path: fileURLToPath(new URL('.' + path, import.meta.url)) });
    }
    return route.abort();
  });
  await page.goto('http://dialogue.test/');
  return page;
}

try {
  // Fine pointer at phone width: compact hover actions remain available and
  // do not consume transcript width before interaction.
  const desktopish = await browser.newContext({ viewport: { width: 375, height: 844 } });
  const fine = await staticPage(desktopish);
  await fine.evaluate(async ({ longTurn, longWord }) => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { NodePanel } = await import('/panels.js');
    const store = await import('/store.js');
    const n = {
      id: 'a', status: 'running', harness: 'probe', model: 'test', progress: { activity: 'editing web/panels.js', activity_events: 9 },
      turns: [
        { role: 'human', text: `Make this robust for ${longWord}`, ts: 1 },
        { role: 'agent', text: longTurn, ts: 2 },
        { role: 'system', label: 'watchdog', text: 'watchdog note', ts: 3 },
      ], questions: [],
    };
    store.set({
      narrow: true, runId: 'run', sel: ['a'], flow: { tasks: [{ id: 'a', harness: 'probe', in: 'Brief' }] },
      snap: { status: 'running', nodes: { a: n } }, fleet: Array.from({ length: 8 }, (_, i) => ({ harness: `alt${i}`, model: `model${i}` })), details: {},
    });
    render(html`<div class="phone"><div class="phone-content"><div class="phone-panel phone-node-panel"><${NodePanel} s=${store.S} phone /></div></div><div class="phone-tabs"></div></div>`, document.querySelector('#panel'));
  }, { longTurn, longWord });

  assert.equal(await fine.locator('.np-acts').count(), 0);
  assert.equal(await fine.locator('.np-stop-inline').count(), 1);
  assert.equal(await fine.locator('.np-more').count(), 1);
  const firstActions = fine.locator('.turn.role-agent .turn-actions').first();
  assert.equal(await firstActions.evaluate(el => getComputedStyle(el).opacity), '0');
  await fine.locator('.turn.role-agent').first().hover();
  assert.equal(await firstActions.evaluate(el => getComputedStyle(el).opacity), '1');
  const metrics = await fine.evaluate(() => {
    const log = document.querySelector('.np-log');
    const human = document.querySelector('.turn.role-human');
    const agent = document.querySelector('.turn.role-agent');
    const send = document.querySelector('.send-round');
    const textarea = document.querySelector('.np-compose textarea');
    const hb = human.getBoundingClientRect(), ab = agent.getBoundingClientRect(), lb = log.getBoundingClientRect(), sb = send.getBoundingClientRect();
    return {
      logOverflow: log.scrollWidth - log.clientWidth,
      docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      humanRightGap: lb.right - hb.right, humanWidth: hb.width, agentLeftGap: ab.left - lb.left,
      sendWidth: sb.width, sendHeight: sb.height, sendRadius: getComputedStyle(send).borderRadius,
      inputFont: getComputedStyle(textarea).fontSize,
      composerRadius: getComputedStyle(document.querySelector('.np-compose')).borderRadius,
    };
  });
  assert.ok(metrics.logOverflow <= 1, JSON.stringify(metrics));
  assert.ok(metrics.docOverflow <= 1, JSON.stringify(metrics));
  assert.ok(metrics.humanRightGap >= 5 && metrics.humanRightGap <= 12, JSON.stringify(metrics));
  assert.ok(metrics.humanWidth < 370, JSON.stringify(metrics));
  assert.ok(Math.abs(metrics.agentLeftGap) <= 1, JSON.stringify(metrics));
  assert.ok(metrics.sendWidth >= 44 && metrics.sendHeight >= 44, JSON.stringify(metrics));
  assert.equal(metrics.sendRadius, '50%');
  assert.equal(metrics.inputFont, '16px');
  assert.equal(metrics.composerRadius, '27px');

  await fine.locator('.np-more').click();
  await fine.locator('.node-sheet').waitFor();
  assert.ok((await fine.locator('.node-sheet .btn').first().boundingBox()).height >= 44);
  const nodeSheetMetrics = await fine.locator('.node-sheet').evaluate((el) => ({ bottom: el.getBoundingClientRect().bottom, overflow: el.scrollHeight - el.clientHeight, overflowY: getComputedStyle(el).overflowY }));
  assert.ok(nodeSheetMetrics.bottom <= 844 && nodeSheetMetrics.bottom > 600, JSON.stringify(nodeSheetMetrics));
  assert.ok(nodeSheetMetrics.overflow > 44, JSON.stringify(nodeSheetMetrics));
  assert.equal(nodeSheetMetrics.overflowY, 'auto');
  await fine.keyboard.press('Escape');
  await fine.locator('.node-sheet').waitFor({ state: 'detached' });
  await fine.waitForFunction(() => document.activeElement?.classList.contains('np-more'));
  await desktopish.close();

  // Coarse-pointer tablets outside the phone shell get the same bottom-sheet
  // grammar and a true 44px overflow target, even when the layout is desktop-wide.
  const tabletContext = await browser.newContext({ viewport: { width: 1024, height: 800 }, isMobile: true, hasTouch: true });
  const tablet = await staticPage(tabletContext);
  await tablet.evaluate(async ({ longTurn }) => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { NodePanel } = await import('/panels.js');
    const store = await import('/store.js');
    const n = { id: 'a', status: 'waiting', harness: 'probe', model: 'test', turns: [{ role: 'agent', text: longTurn, ts: 1 }], questions: [] };
    store.set({
      narrow: false, runId: 'run', sel: ['a'], flow: { tasks: [{ id: 'a', harness: 'probe', in: 'Brief' }] },
      snap: { status: 'running', nodes: { a: n } }, fleet: [], details: {},
    });
    render(html`<div><${NodePanel} s=${store.S} /></div>`, document.querySelector('#panel'));
  }, { longTurn });
  assert.equal(await tablet.evaluate(() => matchMedia('(pointer: coarse)').matches), true);
  const tabletMore = tablet.locator('.turn.role-agent .turn-more').first();
  assert.equal(await tablet.locator('.turn.role-agent .turn-actions').first().evaluate(el => getComputedStyle(el).display), 'none');
  const tabletMoreBox = await tabletMore.boundingBox();
  assert.ok(tabletMoreBox.width >= 44 && tabletMoreBox.height >= 44, JSON.stringify(tabletMoreBox));
  await tabletContext.close();

  // Coarse pointer: inline hover actions disappear, the persistent overflow
  // trigger opens a bottom sheet, and folding is controlled from that sheet.
  const mobile = await browser.newContext({ viewport: { width: 430, height: 844 }, isMobile: true, hasTouch: true });
  const touch = await staticPage(mobile);
  await touch.evaluate(async ({ longTurn, longWord }) => {
    Object.defineProperty(navigator, 'clipboard', { value: { writeText: async (text) => { window.copiedText = text; } }, configurable: true });
    const { html, render } = await import('/vendor/preact-htm.js');
    const { NodePanel } = await import('/panels.js');
    const store = await import('/store.js');
    const n = {
      id: 'a', status: 'waiting', harness: 'probe', model: 'test',
      turns: [
        { role: 'human', text: `Make this robust for ${longWord}`, ts: 1 },
        { role: 'agent', text: longTurn, ts: 2 },
      ],
      questions: [{ id: 1, text: 'Choose the direction with a very long explanation that must wrap instead of pushing the composer horizontally.', options: ['hybrid — use the compare recommendation', 'ops-console']}],
    };
    store.set({
      narrow: true, runId: 'run', sel: ['a'], flow: { tasks: [{ id: 'a', harness: 'probe', in: 'Brief' }] },
      snap: { status: 'running', nodes: { a: n } }, fleet: [{ harness: 'alt', model: 'model-x' }], details: {},
    });
    window.probeNode = n;
    window.renderPhoneNode = () => render(html`<div class="phone"><div class="phone-content"><div class="phone-panel phone-node-panel"><${NodePanel} s=${store.S} phone /></div></div><div class="phone-tabs"></div></div>`, document.querySelector('#panel'));
    window.renderPhoneNode();
  }, { longTurn, longWord });

  assert.equal(await touch.evaluate(() => matchMedia('(pointer: coarse)').matches), true);
  assert.equal(await touch.locator('.turn.role-agent .turn-actions').first().evaluate(el => getComputedStyle(el).display), 'none');
  const more = touch.locator('.turn.role-agent .turn-more').first();
  assert.notEqual(await more.evaluate(el => getComputedStyle(el).display), 'none');
  assert.ok((await more.boundingBox()).width >= 44);
  await more.tap();
  await touch.locator('.turn-sheet').waitFor();
  await touch.waitForTimeout(20);
  assert.equal(await touch.evaluate(() => document.activeElement?.textContent), 'Copy text as shown');
  for (let i = 0; i < 5; i++) await touch.keyboard.press('Tab');
  assert.equal(await touch.evaluate(() => document.activeElement?.textContent), 'Copy text as shown');
  await touch.keyboard.press('Escape');
  await touch.locator('.turn-sheet').waitFor({ state: 'detached' });
  await touch.waitForFunction(() => document.activeElement?.classList.contains('turn-more'));
  assert.equal(await touch.locator('.turn.role-agent.folded').count(), 1);
  await more.tap();
  await touch.locator('.turn-sheet').waitFor();
  await touch.locator('.turn-sheet-scrim').tap({ position: { x: 12, y: 12 } });
  await touch.locator('.turn-sheet').waitFor({ state: 'detached' });
  assert.equal(await touch.locator('.turn.role-agent.folded').count(), 1, 'scrim dismissal must not expand the folded turn');
  assert.equal(await touch.locator('.turn.role-agent .turn-body').count(), 0);
  await touch.waitForFunction(() => document.activeElement?.classList.contains('turn-more'));
  await more.tap();
  await touch.locator('.turn-sheet').waitFor();
  const sheetBox = await touch.locator('.turn-sheet').boundingBox();
  const viewport = touch.viewportSize();
  assert.ok(sheetBox.y + sheetBox.height >= viewport.height - 2);
  await touch.getByRole('button', { name: 'Copy text as shown' }).tap();
  await touch.waitForFunction(() => window.copiedText?.includes('Investigating the dialogue redesign.'));
  assert.equal(await touch.evaluate(() => window.copiedText.includes('detail.\n')), true);
  await more.tap();
  await touch.locator('.turn-sheet').waitFor();
  await touch.getByRole('button', { name: 'Show the whole turn' }).tap();
  await touch.locator('.turn-sheet').waitFor({ state: 'detached' });
  assert.equal(await touch.locator('.turn.role-agent .turn-body').first().isVisible(), true);
  const askMetrics = await touch.evaluate(() => {
    const ask = document.querySelector('.ask-pin');
    const chip = document.querySelector('.ask-chip');
    const cb = chip.getBoundingClientRect();
    return { askOverflow: ask.scrollWidth - ask.clientWidth, chipHeight: cb.height, chipWrap: getComputedStyle(chip).whiteSpace, chipAlign: getComputedStyle(chip).alignItems, askMax: getComputedStyle(ask).maxHeight, overflowY: getComputedStyle(ask).overflowY };
  });
  assert.ok(askMetrics.askOverflow <= 1, JSON.stringify(askMetrics));
  assert.ok(askMetrics.chipHeight >= 44, JSON.stringify(askMetrics));
  assert.equal(askMetrics.chipWrap, 'normal');
  assert.equal(askMetrics.chipAlign, 'center');
  assert.equal(askMetrics.overflowY, 'auto');
  const tableMetrics = await touch.evaluate(() => {
    const log = document.querySelector('.np-log'), wrap = document.querySelector('.md-table-wrap');
    return { logOverflow: log.scrollWidth - log.clientWidth, wrapWidth: wrap.getBoundingClientRect().width, logWidth: log.clientWidth, tableWidth: wrap.querySelector('table').scrollWidth };
  });
  assert.ok(tableMetrics.logOverflow <= 1, JSON.stringify(tableMetrics));
  assert.ok(tableMetrics.wrapWidth <= tableMetrics.logWidth + 1, JSON.stringify(tableMetrics));
  assert.ok(tableMetrics.tableWidth > tableMetrics.wrapWidth, JSON.stringify(tableMetrics));

  // Failure recovery stays transcript-local on phone, but model choice opens
  // the same scrollable bottom-sheet grammar rather than a clipped popover.
  await touch.evaluate(() => {
    Object.assign(window.probeNode, {
      status: 'failed', questions: [], exit_code: 2, session: { id: 'session' },
      stderr: Array.from({ length: 18 }, (_, i) => `stderr diagnostic line ${i}`).join('\n'),
    });
    window.renderPhoneNode();
  });
  assert.equal(await touch.locator('.fail').count(), 1);
  const failureButtons = touch.locator('.fail-a .btn');
  assert.equal(await failureButtons.count(), 2);
  assert.ok((await failureButtons.first().boundingBox()).height >= 44);
  await touch.getByRole('button', { name: 'Rerun on another model' }).tap();
  await touch.locator('.node-sheet').waitFor();
  assert.equal(await touch.locator('.node-sheet .btn').first().innerText(), 'restart on alt · model-x');
  await touch.waitForFunction(() => document.activeElement?.textContent === 'restart on alt · model-x');
  assert.equal(await touch.evaluate(() => document.activeElement?.textContent), 'restart on alt · model-x');
  await touch.keyboard.press('Escape');
  await touch.locator('.node-sheet').waitFor({ state: 'detached' });
  await touch.waitForFunction(() => document.activeElement?.textContent === 'Rerun on another model');

  // A very long handoff and a review must never push a completed result
  // or its tabs out of the viewport. Opening the drawer retains the tab.
  await touch.evaluate(async () => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { NodePanel } = await import('/panels.js');
    const store = await import('/store.js');
    const n = { id: 'review', status: 'done', output: 'Result', harness: 'probe', continues: 'audit',
      turns: [{ role: 'agent', text: 'Review in progress' }],
      review_verdict: { verdict: 'approved', round: 1, target: 'run', summary: 'Audit '.repeat(2000) },
      messages: [{ id: 1, from: 'run', to: 'review', body: 'Handoff '.repeat(2000) }] };
    store.set({ sel: ['review'], flow: { tasks: [{ id: 'review', in: 'Review the report' }] }, snap: { nodes: { review: n } } });
    render(html`<div class="phone"><div class="phone-panel"><${NodePanel} key="review" s=${store.S} phone /></div></div>`, document.querySelector('#panel'));
  });
  assert.deepEqual(await touch.locator('.role-agent .turn-body').allInnerTexts(), ['Review in progress', 'Result']);
  assert.equal(await touch.locator('.prov button').first().innerText(), 'continues: audit');
  for (const name of ['Approved', 'Messages']) {
    await touch.getByRole('button', { name: new RegExp(name) }).tap();
    await touch.locator('dialog[open]').waitFor();
    assert.ok(await touch.locator('.z-detail').evaluate(el => el.scrollHeight > el.clientHeight));
    if (name === 'Messages') assert.equal(await touch.locator('.node-messages li').evaluate(el => getComputedStyle(el).fontSize), '16px');
    await touch.getByRole('button', { name: 'Close', exact: true }).tap();
    await touch.locator('dialog').waitFor({ state: 'detached' });
    assert.equal(await touch.locator('.tabs button.on').innerText(), 'Chat');
  }

  // Keep tab geometry stable and retain edits while checking the report.
  const briefTabs = touch.locator('.np-phone .tabs');
  const briefTop = (await briefTabs.boundingBox()).y;
  await briefTabs.getByText('Settings').tap();
  await touch.getByRole('button', { name: 'Edit settings' }).waitFor();
  assert.ok(Math.abs((await briefTabs.boundingBox()).y - briefTop) < 1);
  assert.equal(await touch.locator('.np-steer').count(), 0);
  await touch.getByRole('button', { name: 'Edit settings' }).tap();
  assert.equal(await touch.getByLabel('Task', { exact: true }).count(), 0);
  const taskField = touch.getByLabel('Expected output');
  await taskField.fill('Recheck the report');
  await briefTabs.getByText('Artifacts').tap();
  await touch.getByText('review-output.md').tap();
  assert.equal(await touch.locator('dialog .report-b').innerText(), 'Result');
  await touch.getByRole('button', { name: 'Close', exact: true }).tap();
  await briefTabs.getByText('Settings').tap();
  assert.equal(await taskField.inputValue(), 'Recheck the report');

  await touch.getByLabel('Working directory').fill('analysis');
  await touch.getByRole('button', { name: 'Run options' }).tap();
  assert.ok(await touch.getByRole('button', { name: /Continue with changes/ }).isDisabled());
  await touch.getByRole('button', { name: 'Close', exact: true }).tap();
  await touch.getByRole('button', { name: 'Discard' }).tap();
  await touch.getByRole('button', { name: 'Edit settings' }).waitFor();

  // Planner reuses the same rail grammar, exposes the proposal as an in-place
  // artifact and keeps the live activity honest.
  await touch.evaluate(async ({ proposal }) => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { Planner } = await import('/panels.js');
    const store = await import('/store.js');
    const chat = {
      id: 'chat', status: 'running', harness: 'probe', model: 'planner-model', session: { id: 's' },
      progress: { activity: 'Edit web/panels.js', activity_events: 14 },
      turns: [
        { role: 'human', text: '```zori-flow\nkeep-this-literal: true\n```', ts: 1 },
        { role: 'agent', text: 'I will inspect the canvas and propose a small DAG.', ts: 2 },
        ...Array.from({ length: 26 }, (_, i) => ({ role: 'agent', text: `Planner progress ${i}: inspected another part of the flow and kept a detailed note.`, ts: 20 + i })),
        { role: 'agent', text: '```zori-flow\nname: proposed\ntasks: []\n```', ts: 60 },
      ],
      proposal,
    };
    store.set({
      narrow: true, chat: 'chat-run', chats: [], chatSnap: { nodes: { chat } }, details: {},
      fleet: [{ harness: 'probe', model: 'planner-model' }], harnesses: [{ name: 'probe' }],
    });
    window.updatePlanner = (patch) => {
      Object.assign(chat, patch);
      store.set({ chatSnap: { nodes: { chat } } });
      render(html`<div class="phone"><div class="phone-panel"><${Planner} s=${store.S} /></div></div>`, document.querySelector('#panel'));
    };
    window.updatePlanner({});
  }, { proposal });

  assert.equal(await touch.locator('.planner-turn').count(), 0);
  assert.ok(await touch.locator('.planner-log .turn.role-human').count() >= 1);
  assert.ok(await touch.locator('.planner-log .turn.role-planner').count() >= 2);
  assert.equal(await touch.locator('.model-tag').first().innerText(), 'planner-model');
  assert.equal(await touch.locator('.planner-live .live-text').innerText(), 'Edit web/panels.js');
  assert.ok(await touch.locator('.prop-nodes .prop-n').count() >= 2);
  const pureProposal = await touch.evaluate(() => {
    const card = document.querySelector('.planner-entry > .prop');
    const entry = card?.closest('.planner-entry');
    return {
      turns: entry?.querySelectorAll('.turn.role-planner').length || 0,
      bodies: entry?.querySelectorAll('.turn-body').length || 0,
      noReply: entry?.innerText.includes('no reply') ?? true,
      header: entry?.querySelector('.turn')?.innerText || '',
    };
  });
  assert.equal(pureProposal.turns, 1, JSON.stringify(pureProposal));
  assert.equal(pureProposal.bodies, 0, JSON.stringify(pureProposal));
  assert.equal(pureProposal.noReply, false, JSON.stringify(pureProposal));
  assert.ok(pureProposal.header.includes('#29'), JSON.stringify(pureProposal));
  const measurePlanner = async (width) => {
    await touch.setViewportSize({ width, height: 844 });
    await touch.waitForTimeout(60);
    return touch.evaluate(() => {
      const log = document.querySelector('.planner-log');
      const card = document.querySelector('.prop');
      const firstAction = document.querySelector('.prop-actions .btn');
      const send = document.querySelector('.planner-send');
      const human = document.querySelector('.planner-log .turn.role-human');
      const lb = log.getBoundingClientRect(), hb = human.getBoundingClientRect();
      return {
        viewportWidth: innerWidth,
        overflow: log.scrollWidth - log.clientWidth,
        cardWidth: card.getBoundingClientRect().width,
        actionHeight: firstAction.getBoundingClientRect().height,
        sendWidth: send.getBoundingClientRect().width,
        humanRightGap: lb.right - hb.right, humanWidth: hb.width,
        humanBodyFont: getComputedStyle(human.querySelector('.turn-body')).fontSize,
      };
    });
  };
  for (const width of [430, 375]) {
    const plannerMetrics = await measurePlanner(width);
    assert.ok(plannerMetrics.overflow <= 1, JSON.stringify(plannerMetrics));
    assert.ok(plannerMetrics.cardWidth <= plannerMetrics.viewportWidth - 24, JSON.stringify(plannerMetrics));
    assert.ok(plannerMetrics.actionHeight >= 44, JSON.stringify(plannerMetrics));
    assert.ok(plannerMetrics.sendWidth >= 44, JSON.stringify(plannerMetrics));
    assert.ok(plannerMetrics.humanRightGap >= 5 && plannerMetrics.humanRightGap <= 12, JSON.stringify(plannerMetrics));
    assert.ok(plannerMetrics.humanWidth < 300, JSON.stringify(plannerMetrics));
    assert.equal(plannerMetrics.humanBodyFont, '16px');
  }

  // At 320px both the toolbar and the composer must fit the viewport.
  await touch.setViewportSize({ width: 320, height: 844 });
  await touch.evaluate(async () => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { Planner } = await import('/panels.js');
    const store = await import('/store.js');
    store.set({
      narrow: true, chat: null, chatSnap: null, details: {}, fleet: [{ harness: 'probe', model: 'planner-model-with-a-very-long-name' }], harnesses: [{ id: 'probe', is_agent: true, supports_model: true, supports_resume: true }],
    });
    render(html`<div class="phone"><div class="phone-panel"><${Planner} s=${store.S} /></div></div>`, document.querySelector('#panel'));
  });
  const controlMetrics = await touch.evaluate(() => {
    const controls = document.querySelector('.planner-controls');
    const rows = [controls, document.querySelector('.planner-compose-row')].map(el => ({ overflow: el.scrollWidth - el.clientWidth }));
    return { overflow: controls.scrollWidth - controls.clientWidth, rows: rows.length, rowOverflow: rows.map(r => r.overflow), doc: document.documentElement.scrollWidth - document.documentElement.clientWidth };
  });
  assert.equal(controlMetrics.rows, 2);
  assert.ok(controlMetrics.overflow <= 1, JSON.stringify(controlMetrics));
  assert.ok(controlMetrics.doc <= 1, JSON.stringify(controlMetrics));
  assert.ok(Math.max(...controlMetrics.rowOverflow) <= 1, JSON.stringify(controlMetrics));
  const selectedPlannerModel = await touch.locator('#planner-model').evaluate(el => el.options[el.selectedIndex]?.textContent);
  assert.ok(selectedPlannerModel.includes('probe · planner-model-with-a-very-long-name'), JSON.stringify({ selectedPlannerModel }));
  await touch.setViewportSize({ width: 430, height: 844 });

  // Follow-tail: reading history is never yanked back by live output; the pill
  // is the explicit way down.
  await touch.evaluate(() => window.updatePlanner({}));
  await touch.locator('.planner-log').evaluate(el => { el.scrollTop = 0; el.dispatchEvent(new Event('scroll')); });
  await touch.evaluate(async () => {
    const store = await import('/store.js');
    const chat = store.S.chatSnap.nodes.chat;
    window.updatePlanner({ turns: [...chat.turns, { role: 'agent', text: 'New planner output', ts: 4 }] });
  });
  await touch.locator('.planner-jump').waitFor();
  assert.equal(await touch.locator('.planner-log').evaluate(el => el.scrollTop), 0);
  await touch.locator('.planner-jump').tap();
  await touch.waitForFunction(() => {
    const el = document.querySelector('.planner-log');
    return el.scrollHeight - el.scrollTop - el.clientHeight <= 2;
  });


  // Soft-keyboard mode is driven by visualViewport compression, hides bottom
  // navigation and pins the shell to the visible height without width tricks.
  await touch.evaluate(async () => {
    const listeners = {};
    const fake = {
      height: innerHeight, scale: 1, offsetTop: 0,
      addEventListener(type, fn) { (listeners[type] ||= []).push(fn); },
      removeEventListener(type, fn) { listeners[type] = (listeners[type] || []).filter((x) => x !== fn); },
    };
    Object.defineProperty(window, 'visualViewport', { value: fake, configurable: true });
    window.fakeViewport = { fake, listeners };
    const { html, render } = await import('/vendor/preact-htm.js');
    const { Phone, openPhoneNode } = await import('/phone.js');
    const store = await import('/store.js');
    const node = { id: 'a', status: 'done', harness: 'probe', model: 'test', session: { id: 's' }, turns: [{ role: 'agent', text: 'done', ts: 1 }], questions: [], output: '', stderr: '', nudges: [], attempts: [] };
    store.set({
      narrow: true, runId: 'run', sel: ['a'], flow: { name: 'keyboard', tasks: [{ id: 'a', harness: 'probe', in: 'x' }] },
      snap: { status: 'completed', nodes: { a: node } }, details: {}, auth: { checked: true, enabled: false, authenticated: true }, settings: { default_cwd: '/tmp' }, toast: null,
    });
    openPhoneNode('a');
    render(html`<${Phone} s=${store.S} parts=${{}} />`, document.querySelector('#panel'));
  });
  await touch.locator('.np-steer textarea').focus();
  await touch.waitForTimeout(80);
  assert.equal(await touch.locator('.phone').evaluate(el => el.classList.contains('kb-open')), false);
  await touch.evaluate(() => {
    window.fakeViewport.fake.height = innerHeight - 240;
    window.fakeViewport.fake.scale = 1.2;
    for (const fn of window.fakeViewport.listeners.resize || []) fn();
  });
  await touch.waitForTimeout(100);
  assert.equal(await touch.locator('.phone').evaluate(el => el.classList.contains('kb-open')), false, 'pinch zoom must not activate keyboard mode');
  await touch.evaluate(() => {
    window.fakeViewport.fake.scale = 1;
    window.fakeViewport.fake.offsetTop = 24;
    for (const fn of window.fakeViewport.listeners.resize || []) fn();
  });
  await touch.waitForSelector('.phone.kb-open');
  const kb = await touch.evaluate(() => ({
    tabs: getComputedStyle(document.querySelector('.phone-tabs')).display,
    top: document.querySelector('.phone-top').getBoundingClientRect().height,
    height: document.querySelector('.phone').getBoundingClientRect().height,
    topPos: document.querySelector('.phone').getBoundingClientRect().top,
    vv: document.documentElement.style.getPropertyValue('--vv-h'),
    metricsHeight: document.querySelector('.np-m').getBoundingClientRect().height,
    visibleMetricSpans: [...document.querySelectorAll('.np-m > span')].filter((el) => getComputedStyle(el).display !== 'none').length,
    expected: innerHeight - 240,
  }));
  assert.equal(kb.tabs, 'none');
  assert.ok(Math.abs(kb.top - 38) <= 1, JSON.stringify(kb));
  assert.ok(Math.abs(kb.height - kb.expected) <= 1, JSON.stringify(kb));
  assert.ok(Math.abs(kb.topPos - 24) <= 1, JSON.stringify(kb));
  assert.equal(kb.vv, `${kb.expected}px`);
  assert.equal(kb.visibleMetricSpans, 0, JSON.stringify(kb));
  assert.ok(kb.metricsHeight <= 1, JSON.stringify(kb));
  await touch.locator('.np-steer textarea').blur();
  await touch.waitForTimeout(120);
  assert.equal(await touch.locator('.phone').evaluate(el => el.classList.contains('kb-open')), false);

  // A draft can visit another chat, be restored and sent exactly once.
  const plannerPage = await staticPage(mobile);
  await plannerPage.evaluate(async () => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { Phone, openPhoneTab } = await import('/phone.js');
    const { set, useStore } = await import('/store.js');
    set({ narrow: true, runs: [{ run_id: 'older', chat_title: 'Earlier conversation' }],
      fleet: ['first', 'second'].map(model => ({ harness: 'probe', model })),
      harnesses: [{ id: 'probe', is_agent: true, supports_model: true, supports_resume: true }] });
    openPhoneTab('planner');
    const App = () => html`<${Phone} s=${useStore()} parts=${{}} />`;
    render(html`<${App} />`, document.querySelector('#panel'));
  });
  const prompt = plannerPage.getByLabel('Message to planner');
  await prompt.fill('Restored draft');
  assert.equal(await plannerPage.locator('.planner-fleet').count(), 0, 'planner-fleet is removed on phone');
  assert.equal(await plannerPage.locator('#planner-model').evaluate((el) => el.tagName), 'SELECT', 'phone keeps native select for planner model');
  await plannerPage.locator('.phone-tabs').getByRole('button', { name: 'Fleet' }).tap();
  await plannerPage.getByRole('button', { name: 'Edit fleet' }).waitFor();
  await plannerPage.locator('.phone-tabs').getByRole('button', { name: 'Planner' }).tap();
  assert.equal(await prompt.inputValue(), 'Restored draft');
  await plannerPage.getByLabel('Chat history').tap();
  await plannerPage.getByRole('button', { name: 'Earlier conversation' }).tap();
  assert.equal(await prompt.inputValue(), '');
  const newChat = plannerPage.getByRole('button', { name: 'New chat', exact: true });
  await newChat.tap();
  assert.equal(await prompt.inputValue(), 'Restored draft');
  await plannerPage.getByLabel('Planner model').selectOption({ label: 'probe · second' });
  await plannerPage.route('**/api/chats', route => route.fulfill({ json: { run_id: 'sent' } }));
  const posted = plannerPage.waitForRequest('**/api/chats');
  await plannerPage.getByLabel('Send planner message').tap();
  const payload = (await posted).postDataJSON();
  assert.deepEqual([payload.prompt, payload.harness, payload.model], ['Restored draft', 'probe', 'second']);
  await plannerPage.locator('.z-model-label').waitFor();
  await newChat.tap();
  assert.equal(await prompt.inputValue(), '');

  // Phone inline PlannerProposal harness/model editing via sheet + native selects,
  // propagating to Place on canvas and Run as new run, and isolated by proposal hash.
  await plannerPage.route('**/api/harnesses/*/models*', route => route.fulfill({ json: { default: 'alt-m1', models: ['alt-m1', 'alt-m2'] } }));
  await plannerPage.route('**/api/runs/chat-phone/place-proposal', route => route.fulfill({ json: { ok: true } }));
  await plannerPage.route('**/api/runs/chat-phone/run-proposal', route => route.fulfill({ json: { run_id: 'phone-run-edited' } }));
  await plannerPage.route('**/api/runs', route => route.fulfill({ json: [] }));
  const installPhoneProposal = async (hash = 'phone-hash-1') => {
    await plannerPage.evaluate(async ({ hash }) => {
      const { openPhoneTab } = await import('/phone.js');
      const { set } = await import('/store.js');
      const p = {
        hash, valid: true, errors: [], warnings: [], status: 'proposed', turn: 1,
        spec: { name: 'phone-flow', tasks: [
          { id: 'build', harness: 'probe', model: 'first', in: 'Build on phone', depends_on: [] },
          { id: 'lint', harness: 'probe', model: 'first', in: 'Lint', depends_on: ['build'] },
        ] },
        preview: [
          { id: 'build', harness: 'probe', model: 'first', depends_on: [] },
          { id: 'lint', harness: 'probe', model: 'first', depends_on: ['build'] },
        ],
      };
      set({
        narrow: true, chat: 'chat-phone', runId: null, flow: { name: 'canvas', tasks: [] }, pos: {}, drafts: {},
        proposalEdits: null,
        fleet: [{ harness: 'probe', model: 'first' }, { harness: 'alt', model: 'alt-m1' }],
        harnesses: [
          { id: 'probe', is_agent: true, supports_model: true, supports_resume: true },
          { id: 'alt', is_agent: true, supports_model: true, supports_resume: true },
          { id: 'plain', is_agent: true, supports_model: false, supports_resume: false },
        ],
        models: {},
        chatSnap: { nodes: { chat: { id: 'chat', status: 'waiting', harness: 'probe', model: 'first' } } },
        details: { 'chat-phone\0chat': { turns: [{ role: 'human', text: 'Plan' }, { role: 'agent', text: 'Here.' }], output: '', stderr: '', proposal: p } },
      });
      openPhoneTab('planner', true);
    }, { hash });
  };
  await installPhoneProposal('phone-hash-1');
  await plannerPage.getByRole('button', { name: 'Change harness and model for build' }).tap();
  await plannerPage.locator('dialog[open]').waitFor();
  await plannerPage.getByLabel('Node harness').selectOption('alt');
  await plannerPage.getByLabel('Node model').selectOption('alt-m2');
  await plannerPage.getByRole('button', { name: 'Done', exact: true }).tap();
  await plannerPage.locator('dialog').waitFor({ state: 'detached' });
  assert.ok((await plannerPage.getByRole('button', { name: 'Change harness and model for build' }).innerText()).includes('alt · alt-m2'));

  await plannerPage.getByRole('button', { name: 'Change harness and model for lint' }).tap();
  await plannerPage.locator('dialog[open]').waitFor();
  await plannerPage.getByLabel('Node harness').selectOption('plain');
  assert.equal(await plannerPage.getByLabel('Node model').count(), 0, 'model select hidden when harness does not support per-run model');
  await plannerPage.getByRole('button', { name: 'Done', exact: true }).tap();
  await plannerPage.locator('dialog').waitFor({ state: 'detached' });
  assert.equal((await plannerPage.getByRole('button', { name: 'Change harness and model for lint' }).innerText()).trim(), 'plain');

  const runReq = plannerPage.waitForRequest('**/api/runs/chat-phone/run-proposal');
  await plannerPage.getByRole('button', { name: 'Run as new run' }).tap();
  const runBody = (await runReq).postDataJSON();
  assert.equal(runBody.hash, 'phone-hash-1');
  assert.equal(runBody.flow.tasks[0].harness, 'alt');
  assert.equal(runBody.flow.tasks[0].model, 'alt-m2');
  assert.equal(runBody.flow.tasks[1].harness, 'plain');
  assert.equal('model' in runBody.flow.tasks[1], false);
  await plannerPage.waitForFunction(async () => (await import('/store.js')).S.runId === 'phone-run-edited');

  await installPhoneProposal('phone-hash-2');
  await plannerPage.getByRole('button', { name: 'Change harness and model for build' }).tap();
  await plannerPage.locator('dialog[open] .prop-agent-fleet .prop-agent-opt', { hasText: 'alt-m1' }).tap();
  await plannerPage.locator('dialog').waitFor({ state: 'detached' });
  await plannerPage.getByRole('button', { name: 'Place on canvas' }).tap();
  const phonePlaced = await plannerPage.evaluate(async () => {
    const { S } = await import('/store.js');
    return S.flow.tasks.map((t) => ({ id: t.id, harness: t.harness, model: t.model ?? null }));
  });
  assert.deepEqual(phonePlaced, [
    { id: 'build', harness: 'alt', model: 'alt-m1' },
    { id: 'lint', harness: 'probe', model: 'first' },
  ]);
  // Each dependency has its own landing point on a converging node.
  await plannerPage.evaluate(async () => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { Phone, showPhoneGraph } = await import('/phone.js');
    const store = await import('/store.js');
    const tasks = [{ id: 'root' }, { id: 'left', depends_on: ['root'] },
      { id: 'right', depends_on: ['root'] }, { id: 'join', depends_on: ['root', 'left', 'right'] }];
    store.set({ runId: null, flow: { name: 'Branch and join', tasks } });
    showPhoneGraph();
    render(html`<${Phone} s=${store.S} parts=${{}} />`, document.querySelector('#panel'));
  });
  await plannerPage.waitForFunction(() => document.querySelectorAll('.zr-wires path').length === 5);
  const endpoints = await plannerPage.locator('.zr-wires circle').evaluateAll(circles =>
    circles.map(circle => [circle.getAttribute('cx'), circle.getAttribute('cy')].join(',')));
  assert.equal(new Set(endpoints).size, 5);
  await plannerPage.close();

  await mobile.close();
  console.log('dialogue phone browser checks passed');
} finally {
  await browser.close();
}
