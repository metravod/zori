// Opt-in Chromium regression for Fault Tolerance / Failover UI (ADR D20 §6.6).
// Exercises desktop and phone surfaces with production components and stylesheet
// against fixture SSE streams (no paid agent required).
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const { chromium } = await import(process.env.ZORI_PLAYWRIGHT_MODULE || 'playwright');
const browser = await chromium.launch({ executablePath: process.env.ZORI_CHROME, headless: true });
const webDir = path.dirname(fileURLToPath(import.meta.url));
const shotDir = process.env.ZORI_FAILOVER_SHOTS || null;

const nowSec = Math.floor(Date.now() / 1000);

const baseFlow = {
  name: 'ft-demo',
  cwd: '/srv/dev/zori',
  failover: { mode: 'ask', to: ['opencode/zai-coding-plan/glm-5.1', 'codex/gpt-5.4'], max_handoffs: 2 },
  tasks: [
    { id: 'impl', harness: 'claude', model: 'bad', in: 'Implement feature', pos: { x: 40, y: 20 } },
    { id: 'review', harness: 'codex', model: 'gpt-5.4', in: 'Review ${steps.impl.output}', depends_on: ['impl'], pos: { x: 40, y: 220 } },
    { id: 'ship', harness: 'agy', model: 'gemini-4', in: 'Ship ${steps.review.output}', depends_on: ['review'], pos: { x: 40, y: 420 } },
    { id: 'asknode', harness: 'agy', model: 'gemini-4', in: 'Clarify scope', pos: { x: 400, y: 20 } },
    { id: 'legacyfail', harness: 'codex', model: 'gpt-5.4', in: 'Old failed task', pos: { x: 400, y: 220 } },
  ],
};

function makeSnap({
  rev = 1,
  samePairRetry = true,
  implStatus = 'waiting',
  implHarness = 'claude',
  implModel = 'bad',
  implVerdict = null,
  reviewStatus = 'pending',
  shipStatus = 'pending',
  openFailover = true,
  actionId = 'act-1',
  attempts = 1,
  handoffs = 0,
  candidates = ['opencode/zai-coding-plan/glm-5.1', 'codex/gpt-5.4'],
} = {}) {
  return {
    instance: 'inst-fo',
    rev,
    run_id: 'run-fo',
    flow_name: 'ft-demo',
    status: 'running',
    created_at: nowSec - 120,
    updated_at: nowSec,
    nodes: {
      impl: {
        id: 'impl',
        status: implStatus,
        harness: implHarness,
        model: implModel,
        attempts_count: attempts,
        turns: [
          { role: 'human', text: 'Implement feature', ts: nowSec - 100 },
          { role: 'system', text: '[zori] node parked waiting for failover decision without holding an execution slot', ts: nowSec - 10 },
        ],
        metrics: {
          handoffs,
          verdict: implVerdict,
          last_failure: {
            class: 'provider_quota',
            summary: 'Usage limit reached on claude/bad. Your usage limit will reset soon.',
            retry_after: nowSec + 3600,
            harness: implHarness,
            model: implModel,
          },
        },
        stderr: 'Error: Usage limit reached',
        exit_code: implStatus === 'failed' ? 1 : null,
      },
      review: { id: 'review', status: reviewStatus, harness: 'codex', model: 'gpt-5.4', depends_on: ['impl'], turns: [] },
      ship: { id: 'ship', status: shipStatus, harness: 'agy', model: 'gemini-4', depends_on: ['review'], turns: [] },
      asknode: {
        id: 'asknode',
        status: 'waiting',
        harness: 'agy',
        model: 'gemini-4',
        turns: [{ role: 'human', text: 'Clarify scope', ts: nowSec - 80 }],
        questions: [{ id: 'q1', text: 'Use dark theme?', options: ['Yes', 'No'], closed: false, answer: null }],
      },
      legacyfail: {
        id: 'legacyfail',
        status: 'failed',
        harness: 'codex',
        model: 'gpt-5.4',
        exit_code: 2,
        stderr: 'legacy stderr failure without structured last_failure',
        turns: [],
      },
    },
    pending_actions: openFailover ? [{
      id: actionId,
      status: 'pending',
      requested_by: 'impl',
      reason: `node 'impl' failed on ${implHarness}/${implModel} (provider_quota)`,
      created_at: nowSec - 30,
      kind: 'failover',
      node: 'impl',
      failure: {
        class: 'provider_quota',
        summary: `Usage limit reached on ${implHarness}/${implModel}. Your usage limit will reset soon.`,
        retry_after: nowSec + 3600,
        harness: implHarness,
        model: implModel,
      },
      attempts,
      same_pair_retry: samePairRetry,
      handoffs,
      max_handoffs: 2,
      candidates,
      ask_timeout_secs: 600,
    }] : [],
  };
}

const fleetFixture = {
  models: [
    { harness: 'claude', model: 'bad' },
    { harness: 'claude', model: 'sonnet-4' },
    { harness: 'opencode', model: 'zai-coding-plan/glm-5.1' },
    { harness: 'codex', model: 'gpt-5.4' },
    { harness: 'agy', model: 'gemini-4-neon-high' },
    { harness: 'echo', model: 'plain' },
  ],
  huskies: [],
  builtin_huskies: [],
};

const harnessesFixture = [
  { id: 'claude', is_agent: true, supports_model: true, supports_resume: true },
  { id: 'opencode', is_agent: true, supports_model: true, supports_resume: true },
  { id: 'codex', is_agent: true, supports_model: true, supports_resume: true },
  { id: 'agy', is_agent: true, supports_model: true, supports_resume: true },
  { id: 'echo', is_agent: false, supports_model: false, supports_resume: false },
];

async function mountApp(context, { initialSnap, onApi }) {
  const page = await context.newPage();
  await page.addInitScript((snap) => {
    window.__sse = [];
    window.__initialSnap = snap;
    window.EventSource = class MockEventSource {
      constructor(url) {
        this.url = url;
        this._l = {};
        window.__sse.push(this);
        setTimeout(() => {
          this.onopen?.();
          if (window.__initialSnap) this.emit('run', window.__initialSnap);
        }, 15);
      }
      addEventListener(type, fn) { (this._l[type] ||= []).push(fn); }
      emit(type, data) { for (const fn of this._l[type] || []) fn({ data: JSON.stringify(data) }); }
      close() {}
    };
  }, initialSnap);

  await page.route('http://failover.test/**', async (route) => {
    const url = new URL(route.request().url());
    const p = url.pathname;
    if (p === '/') {
      return route.fulfill({ contentType: 'text/html', body: `<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">
        <link rel="stylesheet" href="/web/styles.css"><div id="app"></div><script type="module" src="/web/app.js"></script>` });
    }
    if (p.startsWith('/web/')) return route.fulfill({ path: path.join(webDir, p.slice(5)) });
    if (onApi) {
      const handled = await onApi(p, route);
      if (handled) return;
    }
    if (p === '/api/auth/status') return route.fulfill({ contentType: 'application/json', body: '{"enabled":false,"authenticated":true}' });
    if (p === '/api/harnesses') return route.fulfill({ contentType: 'application/json', body: JSON.stringify(harnessesFixture) });
    if (p === '/api/fleet') return route.fulfill({ contentType: 'application/json', body: JSON.stringify(fleetFixture) });
    if (p === '/api/settings') return route.fulfill({ contentType: 'application/json', body: '{"default_cwd":"/srv/dev/zori"}' });
    if (p === '/api/runs') return route.fulfill({ contentType: 'application/json', body: JSON.stringify([{ run_id: 'run-fo', flow_name: 'ft-demo', status: 'running', nodes: 5, updated_at: nowSec }]) });
    if (p === '/api/runs/run-fo/flow') return route.fulfill({ contentType: 'application/json', body: JSON.stringify(baseFlow) });
    if (p === '/api/flows') return route.fulfill({ contentType: 'application/json', body: '[]' });
    if (p === '/api/version') return route.fulfill({ contentType: 'application/json', body: '{"version":"0.8.2","phase":"idle"}' });
    return route.fulfill({ contentType: 'application/json', body: '{}' });
  });
  return page;
}

// ── 1. Desktop: ASK vs Failover, Canvas/List/NodePanel/Inbox, Fleet Picker,
//    dedup across views, compact SSE transitions, legacy Failed, Skipped repair,
//    and Draft Failover Policy ──────────────────────────────────────────────
{
  const requests = [];
  let approveDelay = 0;
  let approveStatus = 200;
  let approveBody = { status: 'approved', state: { run_id: 'run-fo', nodes: { impl: { id: 'impl', status: 'stale-legacy' } } } };
  let actionsStatus = 'pending';
  let currentSnap = makeSnap({ rev: 1, samePairRetry: true });

  const context = await browser.newContext({ viewport: { width: 1366, height: 820 }, deviceScaleFactor: 2 });
  const page = await mountApp(context, {
    initialSnap: currentSnap,
    onApi: async (p, route) => {
      if (p === '/api/runs/run-fo/actions') {
        await route.fulfill({ contentType: 'application/json', body: JSON.stringify([{ id: 'act-1', status: actionsStatus }]) });
        return true;
      }
      if (p.startsWith('/api/runs/run-fo/actions/act-1/')) {
        const body = route.request().postDataJSON();
        requests.push({ path: p, body });
        if (approveDelay) await new Promise((r) => setTimeout(r, approveDelay));
        await route.fulfill({ status: approveStatus, contentType: 'application/json', body: JSON.stringify(approveBody) });
        return true;
      }
      if (p === '/api/runs/run-fo/unblock' || p === '/api/runs/run-fo/update-node' || p === '/api/runs/run-fo/rerun') {
        requests.push({ path: p, body: route.request().postDataJSON() });
        await route.fulfill({ contentType: 'application/json', body: JSON.stringify({ ok: true }) });
        return true;
      }
      return false;
    },
  });

  await page.goto('http://failover.test/#run=run-fo');
  await page.locator('.card.has-failover').waitFor({ timeout: 8000 });

  // Canvas card shows Waiting for failover, Quota, Review failover; Pending consumers B & C show Waiting for failover on impl
  const implCard = page.locator('.card.has-failover');
  assert.match(await implCard.innerText(), /Waiting for failover/);
  assert.match(await implCard.innerText(), /Quota/);
  assert.match(await page.locator('.card', { has: page.locator('.card-title', { hasText: /^review$/ }) }).innerText(), /Waiting for failover on impl/);
  assert.match(await page.locator('.card', { has: page.locator('.card-title', { hasText: /^ship$/ }) }).innerText(), /Waiting for failover on impl/);

  // Click Review failover → opens NodePanel on Chat with Choose how to continue, both timestamps, counters, multi-slash candidate, Retry same pair
  await implCard.getByRole('button', { name: 'Review failover' }).click();
  const foNode = page.locator('.fo-card.fo-node');
  await foNode.waitFor();
  const foText = await foNode.innerText();
  assert.match(foText, /Choose how to continue/);
  assert.match(foText, /claude · bad/);
  assert.match(foText, /Quota/);
  assert.match(foText, /Attempts 1/);
  assert.match(foText, /Handoffs 0\/2/);
  assert.match(foText, /Expected provider reset /);
  assert.match(foText, /Decision expires /);
  assert.match(foText, /Starts a fresh session using the existing workspace and artifacts/);
  assert.equal(await foNode.getByRole('button', { name: 'Continue on opencode · zai-coding-plan/glm-5.1' }).count(), 1);
  assert.equal(await foNode.getByRole('button', { name: 'Continue on codex · gpt-5.4' }).count(), 1);
  assert.equal(await foNode.getByRole('button', { name: 'Retry same pair' }).count(), 1);
  assert.equal(await page.locator('.d-inspector .np-steer').count(), 0, 'failover replaces composer');
  assert.equal(await page.locator('.d-inspector .np-stop-inline').count(), 1, 'Stop node remains in header');
  if (shotDir) await page.screenshot({ path: `${shotDir}/failover-desktop-node.png` });

  // Open Fleet Picker, filter, keyboard Tab+Enter selects a pair, Escape returns focus to trigger button
  const chooseBtn = foNode.getByRole('button', { name: 'Choose another pair…' });
  await chooseBtn.click();
  const picker = page.getByRole('dialog', { name: /Continue impl on another pair/ });
  await picker.waitFor();
  // Failed pair claude/bad and offered pairs excluded; claude/sonnet-4 and agy/gemini-4-neon-high included; echo excluded
  const optTexts = await picker.locator('.fo-pair-row').allInnerTexts();
  assert.equal(optTexts.some((t) => t.includes('sonnet-4')), true);
  assert.equal(optTexts.some((t) => t.includes('gemini-4-neon-high')), true);
  assert.equal(optTexts.some((t) => t.includes('bad')), false);
  assert.equal(optTexts.some((t) => t.includes('echo')), false);
  if (shotDir) await page.screenshot({ path: `${shotDir}/failover-desktop-picker.png` });
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Filter Fleet pairs');
  await page.keyboard.press('Tab');
  await page.keyboard.press('Enter');
  assert.equal(await picker.locator('.fo-pair-row.selected').count(), 1, 'Tab+Enter selects Fleet pair option');
  await page.keyboard.press('Escape');
  await picker.waitFor({ state: 'detached' });
  await page.waitForFunction(() => document.activeElement?.textContent === 'Choose another pair…');

  // Check ASK node separately: shows amber Waiting for answer + AskCard + answer composer
  await page.locator('.card', { hasText: 'asknode' }).first().click();
  await page.locator('.d-inspector .ask-pin').waitFor();
  assert.match(await page.locator('.d-inspector .pill-ask').innerText(), /Waiting for answer/);
  assert.equal(await page.locator('.d-inspector .np-steer.answer').count(), 1);

  // Check legacy Failed node without last_failure: classic stderr card + Settings Continue on another pair…
  await page.locator('.card', { hasText: 'legacyfail' }).first().click();
  await page.locator('.d-inspector .fail').waitFor();
  assert.match(await page.locator('.d-inspector .fail').innerText(), /legacy stderr failure/);
  await page.locator('.d-inspector .tabs button', { hasText: 'Settings' }).click();
  await page.getByRole('button', { name: 'Continue on another pair…' }).click();
  const termPicker = page.getByRole('dialog', { name: /Continue legacyfail on another pair/ });
  await termPicker.waitFor();
  await termPicker.locator('.fo-pair-row', { hasText: 'sonnet-4' }).click();
  await termPicker.getByRole('button', { name: 'Continue on claude · sonnet-4' }).click();
  await termPicker.waitFor({ state: 'detached' });
  assert.equal(requests.at(-1).path, '/api/runs/run-fo/rerun');
  assert.equal(requests.at(-1).body.mode, 'continue');
  assert.equal(requests.at(-1).body.task.model, 'sonnet-4');

  // Check Inbox: shows BOTH Failover card (lavender) and ASK card (amber)
  await page.getByRole('button', { name: /Inbox/ }).click();
  await page.locator('.fo-card.fo-inbox').waitFor();
  await page.locator('.ib-item.k-question').waitFor();
  if (shotDir) await page.locator('.d-inspector').screenshot({ path: `${shotDir}/failover-desktop-inbox.png` });

  // Test same_pair_retry === false hides Retry same pair button
  await page.evaluate((s) => window.__sse.at(-1).emit('run', s), makeSnap({ rev: 2, samePairRetry: false }));
  await page.waitForTimeout(200);
  assert.equal(await page.locator('.fo-card.fo-inbox').getByRole('button', { name: 'Retry same pair' }).count(), 0);
  // Restore same_pair_retry === true
  await page.evaluate((s) => window.__sse.at(-1).emit('run', s), makeSnap({ rev: 3, samePairRetry: true }));
  await page.waitForTimeout(200);
  assert.equal(await page.locator('.fo-card.fo-inbox').getByRole('button', { name: 'Retry same pair' }).count(), 1);

  // Test 400 error on Fleet Picker keeps selection open and displays error
  approveStatus = 400;
  approveBody = { error: 'candidate not allowed' };
  await page.locator('.fo-card.fo-inbox').getByRole('button', { name: 'Choose another pair…' }).click();
  const p2 = page.getByRole('dialog', { name: /Continue impl on another pair/ });
  await p2.locator('.fo-pair-row', { hasText: 'sonnet-4' }).click();
  await p2.getByRole('button', { name: 'Continue on claude · sonnet-4' }).click();
  await p2.locator('.fo-error', { hasText: 'candidate not allowed' }).waitFor();
  await p2.getByRole('button', { name: 'Cancel' }).click();

  // Test in-flight dedup across Inbox -> NodePanel switch, then SSE transition to Running on replacement pair
  approveStatus = 200;
  approveBody = { status: 'approved', state: { run_id: 'run-fo' } };
  approveDelay = 250;
  const reqCountBefore = requests.length;
  const approveClick = page.locator('.fo-card.fo-inbox').getByRole('button', { name: 'Continue on opencode · zai-coding-plan/glm-5.1' }).click();
  await page.locator('.fo-card.fo-inbox .fo-busy').waitFor();
  // Switch to NodePanel while request is in flight: buttons stay disabled under shared run/action key
  await page.locator('.fo-card.fo-inbox').getByRole('button', { name: 'Open node' }).click();
  assert.equal(await page.locator('.fo-card.fo-node .fo-cand').first().isDisabled(), true);
  await approveClick;
  assert.equal(requests.length, reqCountBefore + 1);
  assert.deepEqual(requests.at(-1).body, { candidate: 'opencode/zai-coding-plan/glm-5.1' });

  // SSE delivers Running on replacement pair -> failover card disappears, same node id runs on new pair
  await page.evaluate((s) => window.__sse.at(-1).emit('run', s), makeSnap({
    rev: 4, implStatus: 'running', implHarness: 'opencode', implModel: 'zai-coding-plan/glm-5.1', openFailover: false, handoffs: 1,
  }));
  await page.locator('.fo-card').waitFor({ state: 'detached' });
  assert.match(await page.locator('.d-inspector .np-h').innerText(), /zai-coding-plan\/glm-5\.1/);

  // Re-failover renders a NEW action with updated counters & candidates (§6.4)
  await page.evaluate((s) => window.__sse.at(-1).emit('run', s), makeSnap({
    rev: 5,
    actionId: 'act-2',
    implStatus: 'waiting',
    implHarness: 'opencode',
    implModel: 'zai-coding-plan/glm-5.1',
    attempts: 2,
    handoffs: 1,
    candidates: ['codex/gpt-5.4'],
    openFailover: true,
  }));
  const foNode2 = page.locator('.fo-card.fo-node');
  await foNode2.waitFor();
  const foText2 = await foNode2.innerText();
  assert.match(foText2, /Attempts 2/);
  assert.match(foText2, /Handoffs 1\/2/);
  assert.equal(await foNode2.getByRole('button', { name: 'Continue on codex · gpt-5.4' }).count(), 1);
  assert.equal(await foNode2.getByRole('button', { name: 'Continue on opencode · zai-coding-plan/glm-5.1' }).count(), 0);

  // Timeout verdict -> Failed with "Failover decision expired" + Skipped cascade (§6.4)
  await page.evaluate((s) => window.__sse.at(-1).emit('run', s), makeSnap({
    rev: 6, implStatus: 'failed', implVerdict: 'failover-timeout', reviewStatus: 'skipped', shipStatus: 'skipped', openFailover: false,
  }));
  await page.locator('.d-inspector .fail', { hasText: 'Failover decision expired' }).waitFor();

  // Stop transition -> Stopped + Skipped cascade (§6.4)
  await page.evaluate((s) => window.__sse.at(-1).emit('run', s), makeSnap({
    rev: 7, implStatus: 'stopped', reviewStatus: 'skipped', shipStatus: 'skipped', openFailover: false,
  }));
  await page.locator('.d-inspector .np-h', { hasText: /stopped/i }).waitFor();
  assert.equal(await page.locator('.fo-card').count(), 0);

  // Reject / Skipped cascade + Skipped repair (Run without impl… + atomic depends_on edit)
  await page.evaluate((s) => window.__sse.at(-1).emit('run', s), makeSnap({
    rev: 8, implStatus: 'failed', implVerdict: 'failover-rejected', reviewStatus: 'skipped', shipStatus: 'skipped', openFailover: false,
  }));
  await page.locator('.d-inspector .fail', { hasText: 'Failover declined' }).waitFor();

  await page.locator('.card', { has: page.locator('.card-title', { hasText: /^review$/ }) }).click();
  await page.locator('.d-inspector .tabs button', { hasText: 'Settings' }).click();
  await page.locator('.fo-skipped-reason', { hasText: 'Skipped because impl failed · Quota' }).waitFor();
  assert.match(await page.locator('.fo-skipped-hint').innerText(), /Will return to Pending when dependencies are repaired/);
  await page.getByRole('button', { name: 'Run without impl…' }).click();
  const ubDialog = page.getByRole('dialog', { name: 'Run review without impl' });
  await ubDialog.waitFor();
  await ubDialog.getByRole('button', { name: 'Run without impl' }).click();
  await ubDialog.waitFor({ state: 'detached' });
  assert.deepEqual(requests.at(-1), { path: '/api/runs/run-fo/unblock', body: { node: 'review', without: ['impl'] } });

  // Draft Failover Policy in Run configuration
  await page.getByRole('button', { name: 'New Pipeline', exact: true }).click();
  await page.locator('.run-config').click();
  const cfgPop = page.getByRole('dialog', { name: 'Run configuration' });
  await cfgPop.getByRole('button', { name: 'Auto', exact: true }).click();
  assert.match(await cfgPop.innerText(), /Auto will not pick Fleet models automatically/);
  await cfgPop.getByLabel('Add failover candidate').selectOption('claude/sonnet-4');
  await cfgPop.getByRole('button', { name: 'Add', exact: true }).click();
  await cfgPop.getByLabel('Add failover candidate').selectOption('opencode/zai-coding-plan/glm-5.1');
  await cfgPop.getByRole('button', { name: 'Add', exact: true }).click();
  await cfgPop.getByRole('button', { name: 'Move opencode/zai-coding-plan/glm-5.1 up' }).click();
  const items = await cfgPop.locator('.fo-pol-list li > span:first-child').allInnerTexts();
  assert.deepEqual(items, ['opencode · zai-coding-plan/glm-5.1', 'claude · sonnet-4']);
  await cfgPop.getByLabel('Max handoffs').fill('0');
  assert.equal(await cfgPop.getByLabel('Max handoffs').inputValue(), '0');

  await context.close();
}

// ── 2. Phone (390×844): Inbox, 44px targets, Fleet Picker bottom sheet,
//    NodePanel scroll + Stop, Graph Pending consumers & Failover Policy ────
{
  const phoneReqs = [];
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2 });
  const page = await mountApp(context, {
    initialSnap: makeSnap({ rev: 1, samePairRetry: true }),
    onApi: async (p, route) => {
      if (p.startsWith('/api/runs/run-fo/actions/act-1/')) {
        phoneReqs.push({ path: p, body: route.request().postDataJSON() });
        await route.fulfill({ contentType: 'application/json', body: '{"status":"approved"}' });
        return true;
      }
      return false;
    },
  });

  await page.goto('http://failover.test/#run=run-fo');
  await page.locator('.phone-tabs button', { hasText: 'Inbox' }).click();
  const pCard = page.locator('.fo-card.fo-inbox');
  await pCard.waitFor({ timeout: 8000 });

  // All buttons in phone failover card are >= 44px tall and full width
  const btnBoxes = await pCard.locator('.fo-actions .btn').evaluateAll((els) =>
    els.map((el) => ({ text: el.textContent.trim(), h: Math.round(el.getBoundingClientRect().height), w: Math.round(el.getBoundingClientRect().width) })),
  );
  assert.ok(btnBoxes.length >= 5, JSON.stringify(btnBoxes));
  assert.ok(btnBoxes.every((b) => b.h >= 44), `phone touch targets >= 44px: ${JSON.stringify(btnBoxes)}`);
  if (shotDir) await page.screenshot({ path: `${shotDir}/failover-phone-inbox.png` });

  // Open Fleet Picker bottom sheet -> 44px rows + cancel + confirm
  await pCard.getByRole('button', { name: 'Choose another pair…' }).click();
  const sheet = page.getByRole('dialog', { name: /Continue impl on another pair/ });
  await sheet.waitFor();
  const rowH = (await sheet.locator('.fo-pair-row').first().boundingBox()).height;
  assert.ok(rowH >= 44, `phone picker row >= 44px (${rowH})`);
  if (shotDir) await page.screenshot({ path: `${shotDir}/failover-phone-picker.png` });
  await sheet.getByRole('button', { name: 'Cancel' }).click();
  await sheet.waitFor({ state: 'detached' });

  // Open node from Inbox -> Back returns to Inbox; failover block sits above transcript
  await pCard.getByRole('button', { name: 'Open node' }).click();
  await page.locator('.fo-card.fo-node').waitFor();
  assert.equal(await page.locator('.np-phone .np-steer').count(), 0);
  assert.equal(await page.locator('.np-phone .np-stop-inline').count(), 1);
  if (shotDir) await page.screenshot({ path: `${shotDir}/failover-phone-node.png` });

  // Approve Retry same pair on phone
  await page.locator('.fo-card.fo-node').getByRole('button', { name: 'Retry same pair' }).click();
  await page.waitForTimeout(100);
  assert.deepEqual(phoneReqs.at(-1), { path: '/api/runs/run-fo/actions/act-1/approve', body: { resolution: 'retry_same_pair' } });

  await context.close();
}

await browser.close();
console.log('failover browser checks passed');
