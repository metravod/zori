// Opt-in Chromium regression for interactions that require browser layout.
// Run with the same external Playwright installation as settings.e2e.mjs.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

const { chromium } = await import(process.env.ZORI_PLAYWRIGHT_MODULE || 'playwright');
const browser = await chromium.launch({ executablePath: process.env.ZORI_CHROME });
try {
  const page = await browser.newPage({ viewport: { width: 390, height: 667 } });
  await page.route('http://transcript.test/**', async route => {
    const path = new URL(route.request().url()).pathname;
    if (path === '/') {
      return route.fulfill({ contentType: 'text/html', body: `<!doctype html>
        <link rel="stylesheet" href="/styles.css">
        <div class="phone"><div class="phone-top"></div><div class="phone-body">
          <div class="phone-back"></div><div class="phone-content">
          <div id="panel" class="phone-panel"></div></div></div><div class="phone-tabs"></div></div>` });
    }
    if (path.endsWith('.js') || path === '/styles.css') {
      return route.fulfill({ path: fileURLToPath(new URL('.' + path, import.meta.url)) });
    }
    return route.abort();
  });
  await page.goto('http://transcript.test/');
  await page.evaluate(async () => {
    const { html, render } = await import('/vendor/preact-htm.js');
    const { NodePanel } = await import('/panels.js');
    const store = await import('/store.js');
    const turns = Array.from({ length: 30 }, (_, i) => ({ role: 'agent', text: 'Reply ' + i, ts: i }));
    const n = { status: 'running', turns, questions: [] };
    store.set({ runId: 'test', sel: ['a'], flow: { tasks: [{ id: 'a', harness: 'probe', in: 'Brief' }] }, snap: { nodes: { a: n } } });
    window.updateNode = (patch) => {
      Object.assign(n, patch);
      render(html`<${NodePanel} s=${store.S} phone />`, document.querySelector('#panel'));
    };
    window.updateNode({});
  });

  const log = page.locator('.np-log');
  // A live snapshot can render before the browser delivers the scroll event.
  await log.evaluate(el => {
    el.scrollTop = 0;
    window.updateNode({ progress: { activity: 'reading input', bytes: 50 } });
  });
  await page.locator('.np-jump').waitFor();
  assert.equal(await log.evaluate(el => el.scrollTop), 0);
  await page.locator('.np-jump').click();
  await page.waitForFunction(() => {
    const el = document.querySelector('.np-log');
    return el.scrollHeight - el.scrollTop - el.clientHeight <= 1;
  });

  await page.evaluate(async () => {
    const { S } = await import('/store.js');
    const turns = [...S.snap.nodes.a.turns, { role: 'agent', text: 'New reply', ts: 31 }];
    window.updateNode({ turns });
  });
  assert.ok(await log.evaluate(el => el.scrollHeight - el.scrollTop - el.clientHeight <= 1));

  await page.locator('.np .tabs button').last().focus();
  await page.keyboard.press('Tab');
  assert.equal(await page.locator(':focus').getAttribute('title'), 'Turn actions');
  await page.keyboard.press('Tab');
  assert.equal(await page.locator(':focus').getAttribute('title'), 'Copy the text as shown');
  assert.equal(await page.locator(':focus').evaluate(el => getComputedStyle(el.parentElement).opacity), '1');

  await page.evaluate(() => window.updateNode({
    status: 'waiting', questions: [{ id: 1, text: 'Question line\n'.repeat(70), options: ['yes', 'no'] }],
  }));
  const ask = page.locator('.ask-pin');
  assert.ok(await ask.evaluate(el => el.scrollHeight > el.clientHeight));
  await ask.getByRole('button', { name: 'yes' }).scrollIntoViewIfNeeded();
  assert.ok(await log.evaluate(el => el.clientHeight > 0));
  const composer = await page.locator('.np-compose').boundingBox();
  const tabs = await page.locator('.phone-tabs').boundingBox();
  assert.ok(composer.y + composer.height <= tabs.y);
  console.log('node transcript browser checks passed');
} finally {
  await browser.close();
}
