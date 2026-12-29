// Opt-in Chromium regression for Run Derby UI (ADR run-derby.md / QA art-298 #9).
// Exercises desktop and phone surfaces with production components and stylesheet
// against a fixture run-derby report (no paid agent required).
import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const { chromium } = await import(process.env.ZORI_PLAYWRIGHT_MODULE || 'playwright');
const browser = await chromium.launch({ executablePath: process.env.ZORI_CHROME, headless: true });
const webDir = path.dirname(fileURLToPath(import.meta.url));
const nowSec = Math.floor(Date.now() / 1000);

const judgeFlow = {
  name: 'run-derby:fleet-exp',
  cwd: '/srv/dev/zori',
  tasks: [
    { id: 'judge', harness: 'codex', model: 'gpt-6.2-sol', view: 'derby', runs: ['run-alpha', 'run-beta'], in: 'Compare runs', pos: { x: 80, y: 80 } },
  ],
};

const judgeSnap = {
  instance: 'inst-db',
  rev: 1,
  run_id: 'run-judge',
  flow_name: 'run-derby:fleet-exp',
  status: 'done',
  created_at: nowSec - 180,
  updated_at: nowSec,
  nodes: {
    judge: {
      id: 'judge',
      status: 'done',
      harness: 'codex',
      model: 'gpt-6.2-sol',
      turns: [{ role: 'assistant', text: 'Verdict ready', ts: nowSec - 5 }],
      derby: { turn: 1, fix_rounds: 0, unanchored: 0, state: 'ok' },
    },
  },
  pending_actions: [],
};

const alphaFlow = {
  name: 'feature-x',
  cwd: '/srv/dev/zori',
  tasks: [
    { id: 'impl', harness: 'codex', model: 'gpt-6.2-sol', in: 'Implement feature', pos: { x: 80, y: 80 } },
  ],
};

const alphaSnap = {
  instance: 'inst-db',
  rev: 1,
  run_id: 'run-alpha',
  flow_name: 'feature-x',
  status: 'done',
  created_at: nowSec - 400,
  updated_at: nowSec - 200,
  nodes: {
    impl: { id: 'impl', status: 'done', harness: 'codex', model: 'gpt-6.2-sol', turns: [] },
  },
  pending_actions: [],
};

const patchA = [
  'diff --git a/src/lib.rs b/src/lib.rs',
  'index 1111111..2222222 100644',
  '--- a/src/lib.rs',
  '+++ b/src/lib.rs',
  '@@ -1,2 +1,3 @@',
  ' pub fn answer() -> i32 {',
  '-    41',
  '+    // fixed in alpha',
  '+    42',
  ' }',
].join('\n');

const patchB = [
  'diff --git a/src/lib.rs b/src/lib.rs',
  'index 1111111..3333333 100644',
  '--- a/src/lib.rs',
  '+++ b/src/lib.rs',
  '@@ -1,2 +1,2 @@',
  ' pub fn answer() -> i32 {',
  '-    41',
  '+    42',
  ' }',
].join('\n');

const runDerbyReport = {
  run: 'run-judge',
  node: 'judge',
  status: 'done',
  state: 'ok',
  turn: 1,
  unanchored: 0,
  fixes: { sent: 0, max: 2 },
  check: { command: 'cargo test --quiet', timeout_secs: 120, repeats: 3 },
  analysis: 'Arm **B** finished cleanly with zero failed nodes; arm **A** recovered after a flaky check.',
  difference: { exists: true, answer: 'Arm B was faster and avoided node failures.' },
  rubric: [
    { key: 'run-completed', name: 'Run completed cleanly', scale: [0, 1, 2], labels: { 0: 'Failed', 1: 'Partial', 2: 'All done' } },
    { key: 'artifact-correctness', name: 'Final artifacts correct', scale: [0, 1, 2], labels: { 0: 'Wrong', 1: 'Minor issues', 2: 'Verified' } },
    { key: 'efficiency', name: 'Resource efficiency', scale: [0, 1, 2], labels: { 0: 'Slow', 1: 'Moderate', 2: 'Lean' } },
    { key: 'robustness', name: 'Failure handling', scale: [0, 1, 2], labels: { 0: 'Fragile', 1: 'Recovered', 2: 'Clean' } },
  ],
  arms: [
    {
      letter: 'A',
      id: 'run-alpha',
      run: 'run-alpha',
      harness: 'codex',
      model: 'gpt-6.2-sol',
      skills: [],
      condition: 'fast-fleet',
      status: 'done',
      branch: null,
      output: '[A.2]\nRecovered after one failed stage and passed tests.\n',
      failed_nodes: 1,
      skipped_nodes: 2,
      metrics: { secs: 245, attempts: 4, nudges: 1, retries: 1, asks: 0, timeouts: 0, verdict: 'done', tokens: { input: 18500, output: 3200 }, cost_usd: 0.42, usage_source: 'codex' },
      diff: { files: 1, additions: 2, deletions: 1, paths: ['src/lib.rs'], hunks: [{ file: 'src/lib.rs', lines: [1, 4] }] },
      check: { ran: true, exit_code: 0, timed_out: false, flaky: true, duration_secs: 14, log_tail: 'run 1: ok\nrun 2: fail\nrun 3: ok' },
      nodes: [
        { alias: 'A.1', status: 'failed', metrics: { secs: 65, cost_usd: 0.12 }, diff: { files: 1, additions: 1, deletions: 1 }, output: 'Hit transient error', patch_truncated: false },
        { alias: 'A.2', status: 'done', metrics: { secs: 180, cost_usd: 0.30 }, diff: { files: 1, additions: 2, deletions: 1 }, output: 'Fixed answer() to return 42', patch_truncated: true },
      ],
    },
    {
      letter: 'B',
      id: 'run-beta',
      run: 'run-beta',
      harness: 'claude',
      model: 'sonnet-4',
      skills: ['zori-tdd'],
      condition: 'safe-fleet',
      status: 'done',
      branch: null,
      output: '[B.1]\nSingle-pass fix with zero failed nodes.\n',
      failed_nodes: 0,
      skipped_nodes: 0,
      metrics: { secs: 120, attempts: 1, nudges: 0, retries: 0, asks: 0, timeouts: 0, verdict: 'done', tokens: { input: 9000, output: 1500 }, cost_usd: 0.19, usage_source: 'claude' },
      diff: { files: 1, additions: 1, deletions: 1, paths: ['src/lib.rs'], hunks: [{ file: 'src/lib.rs', lines: [1, 3] }] },
      check: { ran: false, reason: 'worktree-gone' },
      nodes: [
        { alias: 'B.1', status: 'done', metrics: { secs: 120, cost_usd: 0.19 }, diff: { files: 1, additions: 1, deletions: 1 }, output: 'Clean implementation', patch_truncated: false },
      ],
    },
  ],
  overlap: { all: ['src/lib.rs'], some: {}, only: {} },
  approaches: [
    { id: 'ap-1', arm: 'A', title: 'Commented fix in answer()', anchor: { kind: 'hunk', file: 'src/lib.rs', lines: [1, 4], match: 'exact' } },
    { id: 'ap-2', arm: 'B', title: 'Minimal one-line change', anchor: { kind: 'quote', quote: 'Single-pass fix with zero failed nodes.', match: 'exact', start: 6, end: 45 } },
  ],
  scores: [
    { arm: 'A', criterion: 'run-completed', score: 1, note: 'Had 1 failed and 2 skipped nodes', evidence: { kind: 'metric', metric: 'check.flaky', match: 'exact' } },
    { arm: 'A', criterion: 'artifact-correctness', score: 1, note: 'Check repeats were flaky', evidence: { kind: 'metric', metric: 'check.flaky', match: 'exact' } },
    { arm: 'A', criterion: 'efficiency', score: 1, note: 'Longer wall time', evidence: { kind: 'metric', metric: 'secs', match: 'exact' } },
    { arm: 'A', criterion: 'robustness', score: 1, note: 'Recovered via retry', evidence: { kind: 'metric', metric: 'attempts', match: 'exact' } },
    { arm: 'B', criterion: 'run-completed', score: 2, note: 'All nodes done', evidence: { kind: 'metric', metric: 'secs', match: 'exact' } },
    { arm: 'B', criterion: 'artifact-correctness', score: 2, note: 'Minimal diff', evidence: { kind: 'hunk', file: 'src/lib.rs', lines: [1, 3], match: 'exact' } },
    { arm: 'B', criterion: 'efficiency', score: 2, note: 'Half the time and cost', evidence: { kind: 'metric', metric: 'cost_usd', match: 'exact' } },
    { arm: 'B', criterion: 'robustness', score: 2, note: 'No failures', evidence: { kind: 'metric', metric: 'attempts', match: 'exact' } },
  ],
  verdicts: [
    { arm: 'A', score: 4, strengths: ['Recovered from failure'], weaknesses: ['Flaky check', '1 failed / 2 skipped'] },
    { arm: 'B', score: 8, strengths: ['Zero failures', 'Lean diff'], weaknesses: ['Worktree already GCd'] },
  ],
};

async function mountApp(context, { onApi } = {}) {
  const page = await context.newPage();
  await page.addInitScript(({ snaps }) => {
    window.__snaps = snaps;
    window.EventSource = class MockEventSource {
      constructor(url) {
        this.url = url;
        this._l = {};
        const m = /\/api\/runs\/([^/]+)\/ui-events/.exec(url);
        const runId = m ? decodeURIComponent(m[1]) : 'run-judge';
        setTimeout(() => {
          this.onopen?.();
          const snap = window.__snaps[runId];
          if (snap) this.emit('run', snap);
        }, 15);
      }
      addEventListener(type, fn) { (this._l[type] ||= []).push(fn); }
      emit(type, data) { for (const fn of this._l[type] || []) fn({ data: JSON.stringify(data) }); }
      close() {}
    };
  }, { snaps: { 'run-judge': judgeSnap, 'run-alpha': alphaSnap } });

  await page.route('http://derby.test/**', async (route) => {
    const url = new URL(route.request().url());
    const p = url.pathname;
    if (p === '/') {
      return route.fulfill({ contentType: 'text/html', body: `<!doctype html><meta name="viewport" content="width=device-width, initial-scale=1">
        <link rel="stylesheet" href="/web/styles.css"><div id="app"></div><script type="module" src="/web/app.js"></script>` });
    }
    if (p.startsWith('/web/')) return route.fulfill({ path: path.join(webDir, p.slice(5)) });
    if (onApi && await onApi(url, route)) return;
    if (p === '/api/auth/status') return route.fulfill({ contentType: 'application/json', body: '{"enabled":false,"authenticated":true}' });
    if (p === '/api/harnesses') return route.fulfill({ contentType: 'application/json', body: '[{"id":"codex","is_agent":true,"supports_model":true},{"id":"claude","is_agent":true,"supports_model":true}]' });
    if (p === '/api/fleet') return route.fulfill({ contentType: 'application/json', body: '{"models":[],"huskies":[],"builtin_huskies":[]}' });
    if (p === '/api/settings') return route.fulfill({ contentType: 'application/json', body: '{"default_cwd":"/srv/dev/zori"}' });
    if (p === '/api/runs') return route.fulfill({ contentType: 'application/json', body: JSON.stringify([
      { run_id: 'run-judge', flow_name: 'run-derby:fleet-exp', status: 'done', nodes: 1, updated_at: nowSec },
      { run_id: 'run-alpha', flow_name: 'feature-x', status: 'done', nodes: 1, updated_at: nowSec - 200 },
    ]) });
    if (p === '/api/runs/run-judge/flow') return route.fulfill({ contentType: 'application/json', body: JSON.stringify(judgeFlow) });
    if (p === '/api/runs/run-alpha/flow') return route.fulfill({ contentType: 'application/json', body: JSON.stringify(alphaFlow) });
    if (p === '/api/runs/run-judge/derby/judge') {
      if (url.searchParams.get('part') === 'patch') {
        const arm = url.searchParams.get('arm');
        return route.fulfill({ contentType: 'text/plain; charset=utf-8', body: arm === 'A' ? patchA : patchB });
      }
      return route.fulfill({ contentType: 'application/json', body: JSON.stringify(runDerbyReport) });
    }
    if (p === '/api/flows') return route.fulfill({ contentType: 'application/json', body: '[]' });
    if (p === '/api/version') return route.fulfill({ contentType: 'application/json', body: '{"version":"0.8.4","phase":"idle"}' });
    return route.fulfill({ contentType: 'application/json', body: '{}' });
  });
  return page;
}

// ── 1. Desktop (1366×820): run-arm cards, stages, flaky metric, rubric, patches, openRun chip ─
{
  const seenUrls = [];
  const context = await browser.newContext({ viewport: { width: 1366, height: 820 }, deviceScaleFactor: 2 });
  const page = await mountApp(context, {
    onApi: async (url) => { seenUrls.push(url.pathname + url.search); return false; },
  });

  await page.goto('http://derby.test/#run=run-judge');
  await page.getByRole('button', { name: 'Open Derby (judge)' }).click();
  const dlg = page.getByRole('dialog', { name: 'Derby · judge' });
  await dlg.waitFor({ timeout: 8000 });

  // Overview: repeats header + both run-arm cards
  assert.match(await dlg.locator('.db-check-cmd').innerText(), /×3 repeats/);
  const cards = dlg.locator('.db-card');
  assert.equal(await cards.count(), 2);

  const cardA = cards.nth(0);
  const textA = await cardA.innerText();
  assert.match(textA, /run-alpha/);
  assert.match(textA, /whole run/);
  assert.match(textA, /fast-fleet/);
  assert.match(textA, /exit 0 · flaky/);
  assert.match(textA, /1 failed · 2 skipped/);
  assert.equal(await cardA.locator('.db-check.bad').count(), 1);
  assert.equal(await cardA.locator('button.chip[title="Open the compared run"]').innerText(), 'run');
  assert.equal(await cardA.locator('span.chip[title="Experiment condition"]').innerText(), 'fast-fleet');

  // Expand Run · 2 nodes details
  const stagesA = cardA.locator('details.db-stages');
  await stagesA.locator('summary').click();
  const stagesText = await stagesA.innerText();
  assert.match(stagesText, /Run · 2 nodes/);
  assert.match(stagesText, /A\.1/);
  assert.match(stagesText, /A\.2/);
  assert.match(stagesText, /patch truncated/);
  assert.match(stagesText, /Fixed answer\(\) to return 42/);

  const cardB = cards.nth(1);
  const textB = await cardB.innerText();
  assert.match(textB, /run-beta/);
  assert.match(textB, /whole run/);
  assert.match(textB, /safe-fleet/);
  assert.match(textB, /no check/);
  assert.match(textB, /0 failed · 0 skipped/);
  assert.equal(await cardB.locator('.db-check.none').getAttribute('title'), 'check not run: worktree-gone');

  // Metrics tab: check.flaky shows flaky vs n/a
  await dlg.getByRole('button', { name: 'Metrics' }).click();
  const flakyRow = dlg.locator('tr', { hasText: 'check.flaky' });
  assert.match(await flakyRow.innerText(), /flaky/);
  assert.match(await flakyRow.innerText(), /n\/a/);

  // Scores tab: run-level rubric + evidence drawer
  await dlg.getByRole('button', { name: 'Scores' }).click();
  assert.match(await dlg.locator('.db-scores').innerText(), /Run completed cleanly/);
  assert.match(await dlg.locator('.db-scores').innerText(), /Final artifacts correct/);
  await dlg.getByRole('button', { name: /A · Final artifacts correct: 1/ }).click();
  const evDrawer = dlg.getByRole('dialog', { name: 'Score evidence' });
  await evDrawer.waitFor();
  assert.match(await evDrawer.innerText(), /check\.flaky/);
  assert.match(await evDrawer.innerText(), /= flaky/);
  await evDrawer.getByRole('button', { name: 'Close evidence' }).click();

  // Code tab: fetches terminal patch bundles for both run arms
  await dlg.getByRole('button', { name: 'Code' }).click();
  await dlg.locator('.db-pane', { hasText: 'fixed in alpha' }).waitFor();
  assert.ok(seenUrls.includes('/api/runs/run-judge/derby/judge?part=patch&arm=A'));
  assert.ok(seenUrls.includes('/api/runs/run-judge/derby/judge?part=patch&arm=B'));

  // Clicking the 'run' badge switches active run to run-alpha and closes Derby
  await dlg.getByRole('button', { name: 'Overview' }).click();
  await dlg.locator('.db-card').nth(0).locator('button.chip[title="Open the compared run"]').click();
  await dlg.waitFor({ state: 'detached' });
  await page.waitForFunction(() => location.hash.includes('run=run-alpha'));
  assert.ok(seenUrls.includes('/api/runs/run-alpha/flow'));

  await context.close();
}

// ── 2. Phone (390×844): run-arm derby opens without overflow and 'run' badge navigates to compared run ─
{
  const context = await browser.newContext({ viewport: { width: 390, height: 844 }, deviceScaleFactor: 2 });
  const page = await mountApp(context);

  await page.goto('http://derby.test/');
  await page.locator('.phone-tabs button', { hasText: 'Runs' }).click();
  // Run-derby judge belongs in the Research segment, not Pipelines
  assert.equal(await page.locator('.zr-index button', { hasText: 'run-derby:fleet-exp' }).count(), 0);
  await page.locator('.zr-sections button', { hasText: 'Research' }).click();
  await page.locator('.zr-index button', { hasText: 'run-derby:fleet-exp' }).click();
  await page.locator('.zr-node', { hasText: 'judge' }).click();
  await page.getByRole('button', { name: 'Open derby' }).click();
  const dlg = page.getByRole('dialog', { name: 'Derby · judge' });
  await dlg.waitFor({ timeout: 8000 });
  assert.match(await dlg.locator('.db-card').first().innerText(), /whole run/);
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  assert.ok(overflow <= 1, `unexpected phone horizontal overflow: ${overflow}px`);

  await dlg.locator('.db-card').first().locator('button.chip[title="Open the compared run"]').click();
  await dlg.waitFor({ state: 'detached' });
  await page.locator('.zr-node', { hasText: 'impl' }).waitFor({ timeout: 8000 });

  await context.close();
}

await browser.close();
console.log('derby browser checks passed');
