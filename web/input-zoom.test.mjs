import { readFileSync, readdirSync } from 'node:fs';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };

const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
const html = readFileSync(new URL('./index.html', import.meta.url), 'utf8');

const viewport = html.match(/<meta\s+name="viewport"\s+content="([^"]+)"/i)?.[1] || '';
ok('viewport uses device width and initial scale', /width=device-width/.test(viewport) && /initial-scale=1/.test(viewport), viewport);
ok('viewport keeps pinch zoom available', !/user-scalable\s*=\s*(no|0)/i.test(viewport) && !/maximum-scale\s*=\s*1(?:\.0+)?(?:\s|;|,|$)/i.test(viewport), viewport);

function mediaBlock(prelude) {
  const open = css.indexOf(`@media ${prelude} {`);
  if (open < 0) return '';
  const firstBrace = css.indexOf('{', open);
  let depth = 0;
  for (let i = firstBrace; i < css.length; i++) {
    if (css[i] === '{') depth++;
    if (css[i] === '}') {
      depth--;
      if (!depth) return css.slice(firstBrace + 1, i);
    }
  }
  return '';
}

const mobile = mediaBlock('(pointer: coarse), (max-width: 768px)');
ok('mobile input rule is scoped to coarse pointers or narrow viewports', mobile.length > 0);
ok('mobile rule covers text inputs while excluding non-text input types', /input:not\(\[type="checkbox"\],\s*\[type="radio"\][^)]*\[type="hidden"\]\)/.test(mobile));
ok('mobile rule covers textarea and select controls', /(?:^|[\s,])textarea[\s,]/.test(mobile) && /(?:^|[\s,])select[\s,]/.test(mobile));
ok('mobile text controls compute at least 16px', /font-size:\s*16px\b/.test(mobile));
ok('compact orchestration inputs are explicitly overridden', /\.orch-field \.inp[\s\S]*?font-size:\s*16px\b/.test(mobile) && /\.orch-huskies \.inp[\s\S]*?font-size:\s*16px\b/.test(mobile));
ok('mobile input fix does not use important-heavy cascading', !/font-size:[^;]*!important/.test(mobile));

const inlinePins = [];
for (const file of readdirSync(new URL('.', import.meta.url)).filter((name) => name.endsWith('.js'))) {
  const source = readFileSync(new URL(`./${file}`, import.meta.url), 'utf8');
  for (const match of source.matchAll(/<(input|textarea|select)\b[\s\S]*?>/g)) {
    const tag = match[0];
    const type = tag.match(/type="([^"]+)"/)?.[1];
    if (type === 'checkbox' || type === 'radio') continue;
    if (/fontSize|font-size|style=\{\{[^}]*font\b/.test(tag)) inlinePins.push(`${file}: ${tag.slice(0, 120)}`);
  }
}
ok('no interactive text control pins a smaller inline font', inlinePins.length === 0, inlinePins.join('\n'));

if (failed) { console.error(`input-zoom: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`input-zoom: ${passed} cases passed`);
