// The console's own version. When GitHub has a newer release the chip turns
// into a link with an up-chevron: click to install it and restart in place.
// While that runs the chip shows the stage. The derivation helpers stay
// exported for the Node unit suite.
import { html, useState } from './vendor/preact-htm.js';
import { S, applyUpdate, draftCount } from './store.js';
import { Icon, liveNode } from './icons.js';

const STAGES = { downloading: 'downloading', installing: 'installing', restarting: 'restarting' };
const RELEASES = 'https://github.com/metravod/zori/releases/tag/';
const bare = (tag) => (tag || '').replace(/^v/, '');
const RUNNING = ['downloading', 'installing', 'restarting'];

// What the chip shows: nothing until the server answered, the running update
// with its stage, a link when a release is out, else the plain version.
export function versionView(v, updating = false) {
  if (!v?.version) return null;
  const text = `v${v.version}`;
  if (updating || RUNNING.includes(v.phase)) {
    const to = bare(v.target || v.latest);
    // Right after the click the last answer is still `idle`: the job has begun, its stage is not in yet.
    const stage = STAGES[v.phase] || 'updating';
    return { kind: 'busy', text, to, stage, title: `Updating zori ${v.version} → ${to} — the console restarts when done` };
  }
  if (v.available) {
    const to = bare(v.latest);
    return v.can_update
      ? { kind: 'update', text, to, title: `Update zori ${v.version} → ${to}, then restart` }
      : { kind: 'brew', text, to, href: RELEASES + v.latest, title: `zori ${to} is out — Homebrew install: brew upgrade metravod/tap/zori` };
  }
  return { kind: 'plain', text, title: v.phase === 'checking' ? 'Checking for updates…' : v.error ? `Could not check for updates: ${v.error}` : 'Up to date' };
}

// What a restart would interrupt or lose: the confirm step appears only for it.
export function atStake(s) {
  const live = Object.values(s.snap?.nodes || {}).filter((n) => liveNode(n.status)).length
    + (liveNode(s.chatSnap?.nodes?.chat?.status) ? 1 : 0);
  return { live, drafts: draftCount() };
}

export function Version({ s }) {
  const v = versionView(s.version, s.updating);
  const [ask, setAsk] = useState(false);
  if (!v) return null;
  const chevron = html`<${Icon} n="chevU" s=${11} w=${2.4} />`;
  if (v.kind === 'busy') return html`<span class="ver busy" title=${v.title}><i class="ver-spin" /><span>${v.text}${v.to && v.to !== s.version.version ? ` → ${v.to}` : ''}</span><span class="dim">${v.stage}…</span></span>`;
  if (v.kind === 'plain') return html`<span class="ver" title=${v.title}>${v.text}</span>`;
  if (v.kind === 'brew') return html`<a class="ver up" href=${v.href} target="_blank" rel="noopener" title=${v.title}>${v.text} ${chevron}</a>`;
  const click = () => {
    const { live, drafts } = atStake(S);
    if (!live && !drafts) return applyUpdate();
    setAsk(!ask);
  };
  const { live, drafts } = atStake(s);
  const cost = [
    live && `${live} running agent${live > 1 ? 's' : ''} stop${live > 1 ? '' : 's'} (their sessions are kept)`,
    drafts && `${drafts} draft${drafts > 1 ? 's' : ''} not saved on the canvas ${drafts > 1 ? 'are' : 'is'} lost`,
  ].filter(Boolean).join('; ');
  const close = (e) => { e.stopPropagation(); setAsk(false); };
  return html`<span class="menu-wrap ver-wrap">
    <button class="ver up" title=${v.title} aria-expanded=${ask ? 'true' : undefined} onClick=${click}>${v.text} ${chevron}</button>
    ${ask && html`<div class="menu-scrim" onClick=${close} /><div class="dropdown ver-ask">
      <div class="dd-h"><${Icon} n="arrowUp" s=${13} /> Update zori ${s.version.version} → ${v.to}</div>
      <p>The console installs the release and restarts on it; this page reloads when it is back. ${cost[0].toUpperCase()}${cost.slice(1)}.</p>
      <div class="row-in pad"><button class="btn pri" onClick=${() => applyUpdate()}><${Icon} n="arrowUp" s=${12} /> Update and restart</button>
        <button class="btn" onClick=${() => setAsk(false)}>Cancel</button></div>
    </div>`}</span>`;
}
