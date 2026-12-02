// Narrow-viewport console shell: top bar, bottom tabs, inbox and per-tab
// navigation stacks. Pure navigation/derivation helpers stay exported for the
// Node unit suite; browser history wiring is inert outside a browser.
import { html, useEffect, useState } from './vendor/preact-htm.js';
import { S, set, select, nodes, attention, answer, rerun, rerunStale, rejectProposal, applyProposal,
  openRun, openPipeline, newCanvas, runDrafts, draftCount } from './store.js';
import { Runs, Pipelines, Fleet, Planner, NodePanel, RerunMenu, Reply } from './panels.js';
import { Icon, STATUS, dur, runSecs, firstLine } from './icons.js';

export const PHONE_TABS = ['inbox', 'runs', 'launch', 'planner', 'fleet'];
const TAB_DEFS = [
  ['inbox', 'Inbox', 'inbox'], ['runs', 'Runs', 'runs'], ['launch', 'Launch', 'play'],
  ['planner', 'Planner', 'planner'], ['fleet', 'Fleet', 'fleet'],
];
const TAB_LABEL = Object.fromEntries(TAB_DEFS.map(([id, label]) => [id, label]));

export function initialPhoneNav() {
  return { tab: 'inbox', stacks: Object.fromEntries(PHONE_TABS.map((t) => [t, []])) };
}
export function normalizePhoneNav(m) {
  const base = initialPhoneNav();
  if (!m || typeof m !== 'object') return base;
  const tab = PHONE_TABS.includes(m.tab) ? m.tab : base.tab;
  const stacks = { ...base.stacks };
  for (const t of PHONE_TABS) if (Array.isArray(m.stacks?.[t])) stacks[t] = m.stacks[t].filter((e) => e && ['run', 'node', 'compare'].includes(e.v));
  return { tab, stacks };
}
export function phonePushNav(m, entry) {
  const nav = normalizePhoneNav(m), cur = nav.stacks[nav.tab];
  if (!entry || !['run', 'node', 'compare'].includes(entry.v)) return nav;
  if (cur[cur.length - 1]?.v === entry.v) return nav;
  return { ...nav, stacks: { ...nav.stacks, [nav.tab]: [...cur, entry] } };
}
export function phoneTabNav(m, tab, root = false) {
  const nav = normalizePhoneNav(m);
  if (!PHONE_TABS.includes(tab)) return nav;
  const clear = root || tab === nav.tab;
  return { ...nav, tab, stacks: { ...nav.stacks, [tab]: clear ? [] : nav.stacks[tab] } };
}
export function phonePopNav(m, tab = null, depth = null) {
  const nav = normalizePhoneNav(m);
  const t = PHONE_TABS.includes(tab) ? tab : nav.tab;
  const cur = nav.stacks[t];
  const n = depth == null ? Math.max(0, cur.length - 1) : Math.max(0, Math.min(cur.length, depth));
  return { ...nav, tab: t, stacks: { ...nav.stacks, [t]: cur.slice(0, n) } };
}
export const phoneTop = (m) => {
  const nav = normalizePhoneNav(m), stack = nav.stacks[nav.tab];
  return stack[stack.length - 1] || null;
};

// Counts for the inbox summary. Runs are global, but node detail exists only
// for the open run — the contract explicitly keeps the inbox scoped to it.
export function inboxSummary(s) {
  const ns = Object.values(s.snap?.nodes || {});
  return {
    runs: (s.runs || []).filter((r) => !r.chat_title && r.status === 'running').length,
    working: ns.filter((n) => n.status === 'running').length,
    failed: ns.filter((n) => n.status === 'failed').length,
  };
}
export function orderedAttention(items) {
  const order = { question: 0, failed: 1, proposal: 2, stale: 3 };
  return [...items].sort((a, b) => (order[a.kind] ?? 9) - (order[b.kind] ?? 9));
}
export function phoneHostStatus(s) {
  if (s.runId) {
    if (s.conn === 'live') return 'done';
    if (s.conn === 'connecting' || s.conn === 'reconnecting') return 'running';
    if (s.conn === 'idle') return 'pending';
    return 'failed';
  }
  return (s.harnesses || []).length ? 'done' : 'failed';
}
export const chatTitle = (s) => (s.runs || []).find((r) => r.run_id === s.chat)?.chat_title || 'planner chat';

// ── browser navigation ─────────────────────────────────────────────────────
const browser = () => typeof window !== 'undefined' && typeof history !== 'undefined';
const depthOf = (m) => {
  const nav = normalizePhoneNav(m);
  return nav.stacks[nav.tab].length;
};
const histState = (m) => ({ phone: true, tab: normalizePhoneNav(m).tab, depth: depthOf(m) });
function replaceHist(m) {
  if (!browser()) return;
  try { history.replaceState(histState(m), '', location.href); } catch { /* file:// or embedding restrictions */ }
}
function pushHist(m) {
  if (!browser()) return;
  try { history.pushState(histState(m), '', location.href); } catch { /* navigation state remains local */ }
}

export function openPhoneTab(tab, root = false) {
  const next = phoneTabNav(S.m, tab, root);
  set({ m: next });
  replaceHist(next);
}
export function pushPhone(entry) {
  const before = normalizePhoneNav(S.m);
  const next = phonePushNav(before, entry);
  if (next.stacks[next.tab].length === before.stacks[before.tab].length) return;
  set({ m: next });
  pushHist(next);
}
export function showPhoneGraph() {
  set({ m: phoneTabNav(S.m, 'runs', true) });
  pushPhone({ v: 'run' });
}
export function openPhoneNode(id) {
  if (!nodes().some((n) => n.id === id)) return;
  select(id);
  pushPhone({ v: 'node' });
}
export function openPhoneRun(id) {
  openRun(id);
  showPhoneGraph();
}
export async function openPhonePipeline(path) {
  await openPipeline(path);
  if (!S.runId && S.pipelinePath === path) {
    set({ m: phoneTabNav(S.m, 'launch', true) });
    pushPhone({ v: 'run' });
  }
}
export function openPhoneDraft() {
  newCanvas();
  showPhoneGraph();
}
export function phoneBack() {
  const nav = normalizePhoneNav(S.m), depth = nav.stacks[nav.tab].length;
  if (!depth) return;
  const st = browser() ? history.state : null;
  if (st?.phone && st.tab === nav.tab && st.depth > 0) return history.back();
  const next = phonePopNav(nav);
  set({ m: next });
  replaceHist(next);
}

let historyWired = false;
export function wirePhoneHistory() {
  if (historyWired || typeof addEventListener === 'undefined') return;
  historyWired = true;
  addEventListener('popstate', () => {
    if (!S.narrow) return;
    const st = history.state;
    // Hash or external navigation can produce entries without phone state.
    const tab = st?.phone && PHONE_TABS.includes(st.tab) ? st.tab : S.m.tab;
    const depth = st?.phone && Number.isFinite(st.depth) ? st.depth : 0;
    set({ m: phonePopNav(S.m, tab, depth) });
  });
}
export function initPhoneMode() {
  if (typeof matchMedia === 'undefined') return;
  const mq = matchMedia('(max-width: 768px)');
  const sync = () => {
    if (S.narrow !== mq.matches) set({ narrow: mq.matches });
    if (mq.matches) replaceHist(S.m);
  };
  sync();
  if (mq.addEventListener) mq.addEventListener('change', sync);
  else mq.addListener?.(sync);
  wirePhoneHistory();
}

// ── shell ──────────────────────────────────────────────────────────────────
function PhoneTop({ s, count }) {
  const host = typeof location === 'undefined' ? 'local' : location.hostname || 'local';
  return html`<header class="phone-top">
    <div class="logo">ZORI<i /></div>
    <div class="phone-host" title=${host}><i class=${'dot st-' + phoneHostStatus(s)} /> <span>${host}</span></div>
    <button class="phone-bell" aria-label=${`${count} items need attention`} onClick=${() => openPhoneTab('inbox')}>
      <${Icon} n="bell" s=${21} w=${1.8} />${count > 0 && html`<b>${count}</b>`}</button>
  </header>`;
}
function PhoneTabs({ s, nav, count }) {
  return html`<nav class="phone-tabs" aria-label="Console sections">${TAB_DEFS.map(([id, label, icon]) => html`
    <button class=${nav.tab === id ? 'on' : ''} aria-current=${nav.tab === id ? 'page' : undefined} onClick=${() => openPhoneTab(id)}>
      <span class="tab-ic"><${Icon} n=${icon} s=${21} w=${1.7} />${id === 'inbox' && count > 0 && html`<b>${count}</b>`}</span>
      <span>${label}</span></button>`)}
  </nav>`;
}
function BackCrumb({ s, nav, top }) {
  const stack = nav.stacks[nav.tab];
  const label = stack.length <= 1 ? TAB_LABEL[nav.tab]
    : top.v === 'node' ? (s.snap?.flow_name || s.flow?.name || 'run')
    : top.v === 'compare' ? (s.snap?.flow_name || s.flow?.name || 'run') : TAB_LABEL[nav.tab];
  return html`<button class="phone-back" onClick=${phoneBack}><${Icon} n="chevL" s=${15} /> ${label}</button>`;
}

// ── inbox cards ────────────────────────────────────────────────────────────
const Hz = ({ h }) => html`<span class=${'hz hz-' + h}>${h}</span>`;
const runName = (s) => s.snap?.flow_name || s.flow?.name || 'run';
function QuestionCard({ a, s }) {
  const [reply, setReply] = useState(false);
  const n = a.node;
  return html`<article class="pib-card k-question" onClick=${() => openPhoneNode(n.id)}>
    <div class="pib-title"><i class="dot st-waiting" /><b>Question</b><span>${runName(s)}</span></div>
    <div class="pib-meta">${n.id} · <${Hz} h=${n.harness} /> · ${n.model || 'default model'}</div>
    <div class="pib-text">${a.q.text}</div>
    <div class="pib-actions">
      ${(a.q.options || []).map((o, i) => html`<button class=${'btn' + (i === 0 ? ' pri' : '')} onClick=${(e) => { e.stopPropagation(); answer(n.id, o, a.q.id); }}>${o}</button>`)}
      <button class="btn" onClick=${(e) => { e.stopPropagation(); setReply(!reply); }}>Answer…</button>
    </div>
    ${reply && html`<div class="pib-reply" onClick=${(e) => e.stopPropagation()}><${Reply} n=${n} q=${a.q} /></div>`}
  </article>`;
}
function FailedCard({ a, s }) {
  const n = a.node;
  return html`<article class="pib-card k-failed" onClick=${() => openPhoneNode(n.id)}>
    <div class="pib-title"><i class="dot st-failed" /><b>Failed</b><span>${runName(s)}</span></div>
    <div class="pib-meta">${n.id} · <${Hz} h=${n.harness} /> · ${n.model || 'default model'}</div>
    <div class="pib-meta dim">${n.exit_code != null ? `exit ${n.exit_code}` : 'failed'} · watchdog: ${(n.nudges || []).length} nudges · ${dur(runSecs(n))}</div>
    ${firstLine(n.stderr) && html`<div class="pib-text err-text">${firstLine(n.stderr)}</div>`}
    <div class="pib-actions">
      <button class="btn pri" onClick=${(e) => { e.stopPropagation(); rerun(n.id); }}>Rerun</button>
      <${RerunMenu} n=${n} up=${false} current=${false} label="Rerun on…" />
      <button class="btn" onClick=${(e) => { e.stopPropagation(); openPhoneNode(n.id); }}>Log</button>
    </div>
  </article>`;
}
function ProposalCard({ a, s }) {
  const p = a.proposal;
  return html`<article class="pib-card k-proposal">
    <div class="pib-title"><i class="dot st-draft" /><b>Planner proposal</b><span>${chatTitle(s)}</span></div>
    <div class="pib-text">Planner proposes ${p.spec?.tasks?.length || 0} nodes for “${chatTitle(s)}”</div>
    <div class="pib-actions">
      <button class="btn pri" onClick=${() => openPhoneTab('planner')}>Review</button>
      <button class="btn danger" onClick=${() => rejectProposal(p)}>Reject</button>
    </div>
  </article>`;
}
function StaleCard({ a }) {
  const ns = a.nodes, harnesses = [...new Set(ns.map((n) => n.harness))];
  return html`<article class="pib-card k-stale" onClick=${() => ns[0] && openPhoneNode(ns[0].id)}>
    <div class="pib-title"><i class="dot st-stale" /><b>Stale</b></div>
    <div class="pib-meta">${ns.map((n) => n.id).join(', ')} · ${harnesses.map((h) => html`<${Hz} h=${h} />`)} — upstream changed</div>
    <div class="pib-actions"><button class="btn pri" onClick=${(e) => { e.stopPropagation(); rerunStale(); }}>Rerun stale</button></div>
  </article>`;
}
function PhoneInbox({ s }) {
  const sum = inboxSummary(s), items = orderedAttention(attention());
  return html`<section class="phone-inbox">
    <h1>Inbox</h1>
    <div class="pib-summary"><span class="sum-runs">${sum.runs} run${sum.runs === 1 ? '' : 's'} active</span> · <span>${sum.working} agents working</span> · <span class="sum-failed">${sum.failed} failed</span></div>
    <div class="pib-list">${items.map((a) => {
      if (a.kind === 'question') return html`<${QuestionCard} key=${'q' + a.node.id + a.q.id} a=${a} s=${s} />`;
      if (a.kind === 'failed') return html`<${FailedCard} key=${'f' + a.node.id} a=${a} s=${s} />`;
      if (a.kind === 'proposal') return html`<${ProposalCard} key="proposal" a=${a} s=${s} />`;
      return html`<${StaleCard} key="stale" a=${a} />`;
    })}
    ${!items.length && html`<div class="empty big"><${Icon} n="check" s=${20} /><br />Nothing needs you.</div>`}</div>
  </section>`;
}

// ── temporary run surface ──────────────────────────────────────────────────
// Step 3 replaces this ordered list with the vertical level DAG. The shell
// already needs it so Runs/Launch navigation and “Run flow” are functional.
function PhoneRun({ s }) {
  const ns = nodes(s), dr = draftCount();
  const rst = s.runId ? ({ completed: 'done', created: 'pending' }[s.snap?.status] || s.snap?.status || 'pending') : 'draft';
  const title = s.runId ? (s.snap?.flow_name || s.runId) : s.flow?.name;
  return html`<section class="phone-run">
    <div class="phone-run-head">
      <h1>${title}</h1>
      <div class="phone-run-meta"><i class=${'dot st-' + rst} />
        ${s.runId ? s.snap?.status || 'loading' : 'draft flow'} · ${ns.length} nodes</div>
      ${dr > 0 && html`<button class="btn go run-flow" onClick=${() => runDrafts()}><${Icon} n="play" s=${13} /> ${s.runId ? `Run ${dr} new` : `Run flow (${dr})`}</button>`}
    </div>
    <div class="phone-node-list">${ns.map((n) => {
      const st = STATUS[n.status] || STATUS.pending;
      return html`<button class=${'phone-node-row st-' + n.status} onClick=${() => openPhoneNode(n.id)}>
        <span class="pn-main"><i class="dot" /><b>${n.id}</b><span class=${'hz hz-' + n.harness}>${n.harness}</span></span>
        <span class="pn-sub"><span style=${{ color: 'var(--c)' }}>${st.label}</span> · ${n.model || 'default model'} · ${firstLine(n.output) || firstLine(n.stderr) || ''}</span>
      </button>`;
    })}${!ns.length && html`<div class="empty big">No nodes yet.<br /><span class="dim">Open Launch or ask the Planner.</span></div>`}</div>
  </section>`;
}
function ComparePlaceholder() {
  return html`<div class="empty big">Compare opens with the run screen in the next step.</div>`;
}
function PhoneScreen({ s, nav }) {
  const top = phoneTop(nav);
  if (top?.v === 'run') return html`<${PhoneRun} s=${s} />`;
  if (top?.v === 'node') return html`<div class="phone-panel phone-node-panel"><${NodePanel} s=${s} /></div>`;
  if (top?.v === 'compare') return html`<${ComparePlaceholder} />`;
  if (nav.tab === 'inbox') return html`<${PhoneInbox} s=${s} />`;
  if (nav.tab === 'runs') return html`<div class="phone-panel"><${Runs} s=${s} onOpenRun=${openPhoneRun} onNewCanvas=${openPhoneDraft} /></div>`;
  if (nav.tab === 'launch') return html`<div class="phone-panel"><${Pipelines} s=${s} onOpenPipeline=${openPhonePipeline} /></div>`;
  if (nav.tab === 'planner') return html`<div class="phone-panel"><${Planner} s=${s} onPlaceProposal=${(p) => { applyProposal(p); showPhoneGraph(); }} /></div>`;
  return html`<div class="phone-panel"><${Fleet} s=${s} /></div>`;
}

export function Phone({ s }) {
  useEffect(() => { wirePhoneHistory(); }, []);
  const nav = normalizePhoneNav(s.m), top = phoneTop(nav), count = attention().length;
  // A node can disappear when a live graph is patched or the open run changes.
  useEffect(() => {
    if (top?.v !== 'node') return;
    const id = S.sel[0];
    if (!id || !nodes().some((n) => n.id === id)) {
      const next = phonePopNav(S.m);
      set({ m: next });
      replaceHist(next);
    }
  });
  return html`<div class="phone">
    <${PhoneTop} s=${s} count=${count} />
    <div class="phone-body">
      ${top && html`<${BackCrumb} s=${s} nav=${nav} top=${top} />`}
      <div class="phone-content"><${PhoneScreen} s=${s} nav=${nav} /></div>
    </div>
    <${PhoneTabs} s=${s} nav=${nav} count=${count} />
    ${s.toast && html`<div class=${'toast t-' + s.toast.kind} key=${s.toast.at}>${s.toast.text}</div>`}
  </div>`;
}
