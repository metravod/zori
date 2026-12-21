import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { showZymi } from './zymi.js';

const read = (rel) => readFileSync(new URL(rel, import.meta.url), 'utf8');

test('polaris • index.html and manifest.webmanifest wire icons, theme-color and PWA metadata', () => {
  const html = read('./index.html');
  assert.match(html, /<meta\s+name="theme-color"\s+content="#101013"/);
  assert.match(html, /<link\s+rel="icon"\s+href="\/favicon\.ico\?v=7"/);
  for (const sz of [16, 32, 48]) {
    assert.ok(html.includes(`sizes="${sz}x${sz}" href="/web/brand/favicon-${sz}.png?v=7"`), `favicon-${sz}`);
  }
  assert.ok(html.includes('rel="apple-touch-icon" sizes="180x180" href="/web/brand/apple-touch-icon.png?v=8"'));
  assert.ok(html.includes('<meta name="apple-mobile-web-app-title" content="Zori"'));
  assert.ok(html.includes('<link rel="manifest" href="/manifest.webmanifest"'));

  const manifest = JSON.parse(read('./manifest.webmanifest'));
  assert.equal(manifest.name, 'Zori');
  assert.equal(manifest.short_name, 'Zori');
  assert.equal(manifest.id, '/');
  assert.equal(manifest.start_url, '/');
  assert.equal(manifest.scope, '/');
  assert.equal(manifest.display, 'standalone');
  assert.equal(manifest.theme_color, '#101013');
  assert.equal(manifest.background_color, '#101013');
  assert.deepEqual(
    manifest.icons.map((i) => [i.src, i.sizes, i.purpose]),
    [
      ['/web/brand/icon-192.png?v=8', '192x192', 'any'],
      ['/web/brand/icon-512.png?v=8', '512x512', 'any'],
      ['/web/brand/maskable-512.png?v=8', '512x512', 'maskable'],
    ],
  );
  for (const icon of manifest.icons) {
    const filePath = icon.src.replace(/^\/web\//, './').split('?')[0];
    assert.ok(existsSync(fileURLToPath(new URL(filePath, import.meta.url))), `asset exists: ${filePath}`);
  }
});

test('polaris • icons.js maps Polaris mono to planner and keeps sparkles for agy in phone.js', () => {
  const icons = read('./icons.js');
  const phone = read('./phone.js');

  assert.match(icons, /planner:\s*'<g stroke="none" fill="currentColor">[\s\S]*?stroke="currentColor"/);
  assert.match(icons, /sparkles:\s*'<path d="M12 3l1\.8 5\.2L19 10/);
  assert.ok(phone.includes("n.harness === 'agy' ? 'sparkles'"), 'agy uses sparkles icon in phone.js');
  assert.ok(!phone.includes("n.harness === 'agy' ? 'planner'"), 'agy no longer uses planner icon');
});

test('polaris • emblems, Polaris header/glyph, aurora banner and CSS cover both desktop and phone', () => {
  const app = read('./app.js');
  const phone = read('./phone.js');
  const panels = read('./panels.js');
  const css = read('./styles.css');

  for (const [name, src] of [['app.js', app], ['phone.js', phone], ['panels.js', panels], ['styles.css', css]]) {
    assert.ok(!/\bz-sun\b/.test(src), `legacy z-sun removed from ${name}`);
    assert.ok(!/\bz-dawn\b/.test(src), `legacy z-dawn removed from ${name}`);
  }

  assert.ok(app.includes('<span class="d-brand-mark"><button type="button" class="z-lead" aria-label="Zori" aria-haspopup="dialog" onClick=${showZymi}></button><span class="z-word">zori</span></span>'));
  assert.ok(app.includes('z-brand-lockup checking') && app.includes('z-emblem'), 'checking screen uses the Polaris emblem');
  assert.ok(read('./auth.js').includes('z-brand-lockup') && read('./auth.js').includes('z-emblem'), 'auth screen uses the Polaris emblem');
  assert.ok(phone.includes('<div class="logo"><button type="button" class="z-lead" aria-label="Zori" aria-haspopup="dialog" onClick=${showZymi}></button><span class="z-word">zori</span></div>'));
  assert.ok(phone.includes('<div class="zr-title"><h1><button type="button" class="z-lead" aria-label="Zori" aria-haspopup="dialog" onClick=${showZymi}></button>Runs</h1>'));
  assert.ok(panels.includes('<div class="z-aurora" aria-hidden="true"></div>'));
  assert.ok(panels.includes('<strong><button type="button" class="z-lead z-polaris" aria-label="About Zori" aria-haspopup="dialog" onClick=${showZymi}></button>Planner</strong>'));

  assert.ok(css.includes('.desktop .d-brand-mark .z-lead { width: 44px; height: 44px; }'));
  // Wordmark is lowercase in a bundled geometric face; the credits sit above the patch without a background.
  assert.ok(css.includes('@font-face { font-family: "Zori Word"; src: url("./brand/zori-word.woff2?v=8") format("woff2"); font-weight: 600; font-display: swap; }'));
  assert.ok(css.includes('.z-word { font: 600 21px/1 "Zori Word", var(--font-sans); letter-spacing: -.3px; text-transform: lowercase; }'));
  assert.ok(css.includes('dialog.zymi .zymi-credit { margin: 0 0 18px; text-align: center; background: none;'));
  assert.ok(!css.includes('dialog.zymi .zymi-credit { margin: 0 0 18px; text-align: center; background: #'), 'credit has no background');
  assert.ok(css.includes('.phone .zr-title .z-lead { width: 40px; height: 40px;'));
  assert.ok(css.includes('.phone .z-lead, .phone .phone-top .logo .z-lead'));
  assert.ok(css.includes('.phone .z-aurora, .desktop .z-aurora'));
  assert.ok(css.includes('url("./brand/planner-aurora.webp")'));
  assert.ok(css.includes('.desktop .z-toolbar .z-polaris, .desktop .role-planner .role-glyph'));
  assert.ok(css.includes('.phone .z-toolbar .z-polaris, .phone .role-planner .role-glyph'));
  assert.ok(css.includes('url("./brand/planner.svg")'));

  const zymiPos = css.indexOf('button.z-lead, .phone .zr-title button.z-lead');
  const polarisPos = css.indexOf('.desktop .z-toolbar .z-polaris, .desktop .role-planner .role-glyph');
  assert.ok(zymiPos > 0 && polarisPos > zymiPos, 'planner.svg rules override zymi.css button.z-lead');
});

test('polaris • showZymi opens modal dialog once, closes on click/Escape and restores focus', () => {
  const prevDoc = globalThis.document;
  try {
    const bodyChildren = [];
    const makeEl = (tag) => {
      const listeners = new Map();
      const attrs = new Map();
      const el = {
        tagName: tag.toUpperCase(),
        className: '',
        children: [],
        modalOpened: false,
        setAttribute(k, v) { attrs.set(k, v); },
        getAttribute(k) { return attrs.get(k); },
        append(...nodes) { this.children.push(...nodes); },
        addEventListener(type, fn, opts) {
          if (!listeners.has(type)) listeners.set(type, []);
          listeners.get(type).push({ fn, once: !!opts?.once });
        },
        dispatch(type) {
          const list = listeners.get(type) || [];
          listeners.set(type, list.filter((h) => !h.once));
          for (const h of list) h.fn({ target: this, currentTarget: this });
        },
        showModal() { this.modalOpened = true; },
        close() { this.modalOpened = false; this.dispatch('close'); },
        remove() {
          const idx = bodyChildren.indexOf(this);
          if (idx >= 0) bodyChildren.splice(idx, 1);
        },
      };
      return el;
    };

    globalThis.document = {
      createElement: makeEl,
      body: { append(el) { bodyChildren.push(el); } },
      querySelector(sel) {
        if (sel === 'dialog.zymi') return bodyChildren.find((el) => el.tagName === 'DIALOG' && el.className === 'zymi') || null;
        return null;
      },
    };

    let focusCalls = [];
    const trigger = { isConnected: true, focus(opts) { focusCalls.push(opts); } };

    showZymi({ currentTarget: trigger });
    assert.equal(bodyChildren.length, 1);
    const dialog = bodyChildren[0];
    assert.equal(dialog.className, 'zymi');
    assert.equal(dialog.getAttribute('aria-label'), 'Zori · zymi-core');
    assert.equal(dialog.modalOpened, true);
    assert.equal(dialog.children.length, 3);
    const credit = dialog.children[0];
    assert.equal(credit.className, 'zymi-credit');
    assert.equal(credit.children.length, 2);
    assert.deepEqual(credit.children[0].children.filter((n) => typeof n === 'object').map((a) => a.getAttribute('href')), ['https://github.com/metravod/zymi-core']);
    assert.deepEqual(credit.children[0].children.filter((n) => typeof n === 'object').map((a) => a.textContent), ['zymi-core']);
    assert.deepEqual(credit.children[1].children.filter((n) => typeof n === 'object').map((a) => [a.textContent, a.getAttribute('href')]), [['metravod', 'https://t.me/metravods']]);
    assert.ok(credit.children[1].children[1].getAttribute('target') === '_blank');
    assert.match(dialog.children[1].src, /\/brand\/zymi\.webp$/);
    assert.equal(dialog.children[2].getAttribute('aria-label'), 'Close');
    assert.equal(dialog.children[2].textContent, '×');

    // Second call while open does not spawn a duplicate dialog.
    showZymi({ currentTarget: trigger });
    assert.equal(bodyChildren.length, 1);

    // Click closes, removes dialog, and returns focus to the trigger.
    dialog.dispatch('click');
    assert.equal(bodyChildren.length, 0);
    assert.deepEqual(focusCalls, [{ preventScroll: true }]);

    // Reopen and simulate native Escape (fires 'close' directly).
    showZymi({ currentTarget: trigger });
    assert.equal(bodyChildren.length, 1);
    bodyChildren[0].dispatch('close');
    assert.equal(bodyChildren.length, 0);
    assert.deepEqual(focusCalls, [{ preventScroll: true }, { preventScroll: true }]);
  } finally {
    globalThis.document = prevDoc;
  }
});
