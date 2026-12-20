// Narrow-viewport console shell: top bar, bottom tabs, inbox and per-tab
// navigation stacks. Pure navigation/derivation helpers stay exported for the
// Node unit suite; browser history wiring is inert outside a browser.
import { html, useEffect, useState } from './vendor/preact-htm.js';
import { S, set, select, nodes, attention, answer, rerun, rerunStale, applyProposal, activePlannerProposal, proposalStatus, approveAction, rejectAction,
  useNow, openRun, openAnalysis, closeAnalysis, openDerby, closeDerby, openPipeline, newCanvas, runDrafts, draftCount, hasPlannerNode, setOrchestration, stopRun, saveSettings, editFleet, logout } from './store.js';
import { Runs, Pipelines, Fleet, Planner, NodePanel, RerunMenu, Reply } from './panels.js';
import { Card } from './canvas.js';
import { isBatchAction, batchActionView } from './store.js';
import { levels } from './graph.js';
import { Icon, dur, clock, runSecs, nowSecs, liveNode, firstLine } from './icons.js';
import { Version } from './version.js';

export const PHONE_TABS = ['inbox', 'runs', 'launch', 'planner', 'fleet'];
const STACK_VIEWS = ['run', 'node', 'analysis', 'derby'];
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
  for (const t of PHONE_TABS) if (Array.isArray(m.stacks?.[t])) stacks[t] = m.stacks[t].filter((e) => e && STACK_VIEWS.includes(e.v));
  return { tab, stacks };
}
export function phonePushNav(m, entry) {
  const nav = normalizePhoneNav(m), cur = nav.stacks[nav.tab];
  if (!entry || !STACK_VIEWS.includes(entry.v)) return nav;
  const prev = cur[cur.length - 1];
  // Same view on the same subject is a no-op; a different subject must stack.
  // `derby` carries a node like `analysis` does, so the comparison keys on the
  // fields rather than on the view name — deduping every same-view push made
  // "Open derby" on a second node a silent no-op (review).
  if (prev?.v === entry.v && (entry.node === undefined
    || (prev.node === entry.node && prev.idea === entry.idea))) return nav;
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
  const order = { question: 0, action: 1, failed: 2, stale: 3 };
  return [...items].sort((a, b) => (order[a.kind] ?? 9) - (order[b.kind] ?? 9));
}
export function phoneHostStatus(s) {
  if (s.runId) {
    if (s.conn === 'live') return 'done';
    if (s.conn === 'connecting' || s.conn === 'reconnecting') return 'running';
    if (s.conn === 'idle') return 'pending';
    return 'failed';
  }
  if (s.hostLoaded === false) return 'pending';
  return (s.harnesses || []).length ? 'done' : 'failed';
}
// Run header numbers, shared with the desktop top bar.
export function runMeta(s, now = nowSecs()) {
  const ns = nodes(s).filter((n) => !n.draft), done = ns.filter((n) => n.status === 'done').length;
  const t0 = s.snap?.created_at, live = s.snap?.status === 'running';
  const elapsed = t0 ? (live ? Math.floor(now / 1000) : s.snap.updated_at) - t0 : 0;
  return { ns, done, total: ns.length, elapsed: Math.max(0, elapsed), live: ns.some((n) => liveNode(n.status)) };
}
export const runStatus = (s) => (s.runId ? ({ completed: 'done', created: 'pending' }[s.snap?.status] || s.snap?.status || 'pending') : 'draft');

// Nodes grouped into level rows (longest-path level from graph.js); within a
// level the canvas order (y, then x) is kept so phone and desktop agree.
export function flowRows(ns) {
  const lv = levels(ns), rows = [];
  for (const n of ns) {
    const l = Math.max(0, lv.get(n.id) ?? 0);
    (rows[l] ||= []).push(n);
  }
  return rows.filter(Boolean).map((r) => r.sort((a, b) => (a.y ?? 0) - (b.y ?? 0) || (a.x ?? 0) - (b.x ?? 0)));
}
// The connector bus between two level rows, as percentages of the row width
// (slots are equal-width, gapless flex children). Stems rise from parents that
// feed anything below; drops fall into children that have inputs.
export function busGeometry(upper, lower, ns) {
  const center = (i, len) => ((i + 0.5) / len) * 100;
  const feeds = new Set(ns.flatMap((n) => n.depends_on || []));
  const ids = new Set(ns.map((n) => n.id));
  const stems = upper.map((n, i) => (feeds.has(n.id) ? center(i, upper.length) : null)).filter((x) => x != null);
  const drops = lower.map((n, i) => ((n.depends_on || []).some((d) => ids.has(d)) ? center(i, lower.length) : null)).filter((x) => x != null);
  if (!stems.length || !drops.length) return null;
  const all = [...stems, ...drops];
  return { stems, drops, bar: [Math.min(...all), Math.max(...all)] };
}
// Back-crumb label: what the previous stack entry shows.
export function crumbLabel(stack, tab, run) {
  const prev = stack[stack.length - 2];
  if (!prev) return TAB_LABEL[tab] || tab;
  if (prev.v === 'run') return run;
  if (prev.v === 'analysis') return 'Analysis';
  if (prev.v === 'derby') return 'Derby';
  return 'Node';
}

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
  if (!S.runId && S.pipelinePath === path && normalizePhoneNav(S.m).tab === 'launch') {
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
  applyBack(next);
  replaceHist(next);
}

function applyBack(next) {
  if (phoneTop(S.m)?.v === 'analysis' && S.analysis) {
    const entry = phoneTop(next);
    if (entry?.v !== 'analysis') closeAnalysis();
    else {
      const a = S.analysis;
      set({ analysis: { ...a, idea: entry.idea || null, view: entry.idea || !a.report ? 'idea' : 'report' } });
    }
  }
  const leavingDerby = phoneTop(S.m)?.v === 'derby' && S.derby && phoneTop(next)?.v !== 'derby';
  const judge = leavingDerby && S.derby.node;
  set({ m: next, ...(judge && phoneTop(next)?.v === 'node' ? { sel: [judge], selEdge: null } : {}) });
  if (leavingDerby) closeDerby();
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
    applyBack(phonePopNav(S.m, tab, depth));
  });
}
export function initPhoneMode() {
  if (typeof matchMedia === 'undefined') return;
  const mq = matchMedia('(max-width: 768px)');
  const sync = () => {
    if (S.narrow !== mq.matches) set({ narrow: mq.matches });
    if (mq.matches) {
      replaceHist(S.m);
      if (S.derby && !S.m.stacks[S.m.tab].some((e) => e.v === 'derby' && e.node === S.derby.node)) pushPhone({ v: 'derby', node: S.derby.node });
      if (S.analysis && phoneTop(S.m)?.v !== 'analysis') {
        pushPhone({ v: 'analysis', node: S.analysis.node });
        if (S.analysis.idea) pushPhone({ v: 'analysis', node: S.analysis.node, idea: S.analysis.idea });
      }
    }
  };
  sync();
  if (mq.addEventListener) mq.addEventListener('change', sync);
  else mq.addListener?.(sync);
  wirePhoneHistory();
}

// Soft-keyboard mode: visualViewport is the reliable signal on iOS Safari and
// Android Chrome; focus is only a fallback for engines without it. The mode is
// scoped to dialogue composers/replies so opening a select or renaming a title
// does not collapse the whole shell.
export function keyboardCompressed(innerHeight, viewportHeight, scale = 1) {
  const pinchScale = Number.isFinite(scale) ? scale : 1;
  return Number.isFinite(innerHeight) && Number.isFinite(viewportHeight) && pinchScale <= 1.05 && innerHeight - viewportHeight > 120;
}
function usePhoneKeyboard() {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (typeof document === 'undefined' || typeof window === 'undefined') return undefined;
    const vv = window.visualViewport;
    const root = document.documentElement;
    const update = () => {
      const el = document.activeElement;
      const composer = el?.closest?.('.np-steer, .planner-compose, .pib-reply, .analysis-chat');
      const compressed = !!vv && keyboardCompressed(window.innerHeight, vv.height, vv.scale);
      const open = !!composer && (vv ? compressed : true);
      if (open && vv) {
        root.style.setProperty('--vv-h', `${vv.height}px`);
        root.style.setProperty('--vv-top', `${vv.offsetTop || 0}px`);
      } else {
        root.style.removeProperty('--vv-h');
        root.style.removeProperty('--vv-top');
      }
      setOpen(open);
    };
    let blurTimer;
    const later = () => { clearTimeout(blurTimer); blurTimer = setTimeout(update, 60); };
    document.addEventListener('focusin', update);
    document.addEventListener('focusout', later);
    vv?.addEventListener?.('resize', update);
    vv?.addEventListener?.('scroll', update);
    update();
    return () => {
      clearTimeout(blurTimer);
      document.removeEventListener('focusin', update);
      document.removeEventListener('focusout', later);
      root.style.removeProperty('--vv-h');
      root.style.removeProperty('--vv-top');
      vv?.removeEventListener?.('resize', update);
      vv?.removeEventListener?.('scroll', update);
    };
  }, []);
  return open;
}

// ── shell ──────────────────────────────────────────────────────────────────
function PhoneTop({ s, count }) {
  const host = typeof location === 'undefined' ? 'local' : location.hostname || 'local';
  return html`<header class="phone-top">
    <div class="logo">ZORI<i /></div>
    <div class="phone-host" title=${host}><i class=${'dot st-' + phoneHostStatus(s)} /> <span>${host}</span></div>
    <${Version} s=${s} />
    ${s.auth?.enabled && s.auth.authenticated && html`<button class="phone-bell" aria-label="Sign out" title="Sign out" onClick=${logout}>
      <${Icon} n="logout" s=${19} w=${1.8} /></button>`}
    <button class="phone-bell" aria-label=${`${count} items need attention`} onClick=${() => openPhoneTab('inbox')}>
      <${Icon} n="bell" s=${21} w=${1.8} />${count > 0 && html`<b>${count}</b>`}</button>
  </header>`;
}
function PhoneTabs({ s, nav, count }) {
  return html`<nav class="phone-tabs" aria-label="Console sections">${TAB_DEFS.map(([id, label, icon]) => {
    const proposal = id === 'planner' ? activePlannerProposal() : null;
    return html`
    <button class=${nav.tab === id ? 'on' : ''} aria-current=${nav.tab === id ? 'page' : undefined} onClick=${() => openPhoneTab(id)}>
      <span class="tab-ic"><${Icon} n=${icon} s=${21} w=${1.7} />${id === 'inbox' && count > 0 && html`<b>${count}</b>`}${proposal && html`<b class="prop-dot" title=${'Planner proposal ' + proposalStatus(proposal)} />`}</span>
      <span>${label}</span></button>`;
  })}
  </nav>`;
}
function BackCrumb({ s, nav }) {
  const label = crumbLabel(nav.stacks[nav.tab], nav.tab, runName(s));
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
    ${firstLine(n.stderr || n.stderr_preview) && html`<div class="pib-text err-text">${firstLine(n.stderr || n.stderr_preview)}</div>`}
    <div class="pib-actions">
      <button class="btn pri" onClick=${(e) => { e.stopPropagation(); rerun(n.id); }}>Rerun</button>
      <${RerunMenu} n=${n} up=${false} current=${false} label="Rerun on…" />
      <button class="btn" onClick=${(e) => { e.stopPropagation(); openPhoneNode(n.id); }}>Log</button>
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
function PhoneActionCard({ a, s }) {
  const action = a.action;
  const task = action.task;
  const batch = isBatchAction(action) ? batchActionView(action) : null;
  const findings = action.verdict?.findings || [];
  const proposed = batch ? [] : (action.tasks || action.proposed_tasks || []);
  const held = batch ? batch.held : (action.held_downstream || []);
  const decide = (e, fn) => { e.stopPropagation(); fn(); };
  const title = batch ? `${batch.requester} proposes ${batch.count} node${batch.count === 1 ? '' : 's'}` : action.kind === 'spawn'
    ? `${action.requested_by} proposes ${task?.id || 'a spawn'}`
    : action.kind === 'feedback-iteration'
      ? `${action.reviewer} proposes iteration ${action.round + 1}`
      : 'Review gate escalation';
  return html`<article class="pib-card k-action">
    <div class="pib-title"><i class="dot st-waiting" /><b>Approval</b><span>${runName(s)}</span></div>
    <div class="pib-meta">${action.id} · ${title}${batch?.depth != null ? ` · depth ${batch.depth}` : ''}</div>
    ${batch && html`<ul class="pib-tasks">${batch.rows.map((r) => html`<li key=${r.id}><b>${r.id}</b>${r.independent ? ' · independent' : ''} <span class="dim">${r.spec}</span>${r.summary ? html`<div class="clip">${r.summary}</div>` : null}</li>`)}</ul>
      ${batch.relations.length > 0 && html`<div class="pib-meta">${batch.relations.join(' · ')}</div>`}`}
    ${!batch && task?.in && html`<div class="pib-text">${firstLine(task.in)}</div>`}
    ${action.reason && html`<div class="pib-text">${action.reason}</div>`}
    ${findings.length > 0 && html`<div class="pib-text">${findings.slice(0, 3).map((f) => `[${f.severity}] ${f.message}`).join('\n')}</div>`}
    ${proposed.length > 0 && html`<div class="pib-meta dim">proposed: ${proposed.map((t) => t.id).join(', ')}</div>`}
    ${held.length > 0 && html`<div class="pib-meta dim">holding: ${held.join(', ')}</div>`}
    <div class="pib-actions">
      ${action.kind !== 'review-escalation' && html`<button class="btn pri" onClick=${(e) => decide(e, () => approveAction(action.id))}>${batch ? `Approve all ${batch.count}` : action.kind === 'feedback-iteration' ? 'Approve iteration' : 'Approve'}</button>
        <button class="btn" onClick=${(e) => decide(e, () => rejectAction(action.id))}>${batch ? 'Reject batch' : action.kind === 'feedback-iteration' ? 'Accept anyway' : 'Reject'}</button>`}
      ${action.kind === 'review-escalation' && html`<button class="btn pri" onClick=${(e) => decide(e, () => approveAction(action.id, { resolution: 'continue_downstream' }))}>Continue downstream</button>
        ${proposed.length > 0 && html`<button class="btn" onClick=${(e) => decide(e, () => approveAction(action.id, { resolution: 'spawn_extra_round' }))}>Extra round</button>`}
        <button class="btn" onClick=${(e) => decide(e, () => rejectAction(action.id, 'review gate rejected by operator'))}>Stop branch</button>`}
    </div>
  </article>`;
}
export function PhoneInbox({ s }) {
  const sum = inboxSummary(s), items = orderedAttention(attention());
  return html`<section class="phone-inbox">
    <h1>Inbox</h1>
    <div class="pib-summary"><span class="sum-runs">${sum.runs} run${sum.runs === 1 ? '' : 's'} active</span> · <span>${sum.working} agents working</span> · <span class="sum-failed">${sum.failed} failed</span></div>
    <div class="pib-list">${items.map((a) => {
      if (a.kind === 'question') return html`<${QuestionCard} key=${'q' + a.node.id + a.q.id} a=${a} s=${s} />`;
      if (a.kind === 'action') return html`<${PhoneActionCard} key=${a.action.id} a=${a} s=${s} />`;
      if (a.kind === 'failed') return html`<${FailedCard} key=${'f' + a.node.id} a=${a} s=${s} />`;
      return html`<${StaleCard} key="stale" a=${a} />`;
    })}
    ${!items.length && html`<div class="empty big"><${Icon} n="check" s=${20} /><br />Nothing needs you.</div>`}</div>
  </section>`;
}

// ── run: vertical level DAG ────────────────────────────────────────────────
function Bus({ g }) {
  return html`<div class="pf-bus" aria-hidden="true">
    ${g.stems.map((x) => html`<i class="pf-stem" style=${{ left: `${x}%` }} />`)}
    <i class="pf-bar" style=${{ left: `${g.bar[0]}%`, width: `${g.bar[1] - g.bar[0]}%` }} />
    ${g.drops.map((x) => html`<i class="pf-drop" style=${{ left: `${x}%` }} />`)}
  </div>`;
}
function RunSheet({ s, onClose, onFolder }) {
  const stale = nodes(s).filter((n) => n.status === 'stale').length, dr = draftCount();
  const act = (f) => () => { onClose(); f(); };
  return html`<div class="ph-sheet-scrim" onClick=${onClose}>
    <div class="ph-sheet" role="menu" onClick=${(e) => e.stopPropagation()}>
      ${stale > 0 && html`<button class="btn" onClick=${act(rerunStale)}><${Icon} n="refresh" s=${14} /> Rerun stale (${stale})</button>`}
      ${dr > 0 && html`<button class="btn" onClick=${act(() => runDrafts())}><${Icon} n="play" s=${14} /> ${s.runId ? `Run ${dr} new` : `Run flow (${dr})`}</button>`}
      <button class="btn" onClick=${act(onFolder)}><${Icon} n="folder" s=${14} /> ${s.settings?.default_cwd || 'Choose project folder'}</button>
      ${s.auth?.enabled && s.auth.authenticated && html`<button class="btn" onClick=${act(logout)}><${Icon} n="logout" s=${14} /> Sign out</button>`}
      <button class="btn" onClick=${onClose}>Cancel</button>
    </div></div>`;
}
const PHONE_ORCH_MODES = [['manual', 'Manual'], ['assisted', 'Assisted'], ['autonomous', 'Autonomous']];
function PhoneOrchBar({ s }) {
  const mode = s.flow?.orchestration?.mode || 'manual';
  const needsOrch = hasPlannerNode(s) && mode === 'manual';
  return html`<div class=${'phone-orch' + (needsOrch ? ' needs-orch' : '')}>
    <div class="phone-orch-seg" role="group" aria-label="Orchestration mode">
      ${PHONE_ORCH_MODES.map(([m, label]) => html`<button type="button"
        class=${'orch-pill m-' + m + (mode === m ? ' on' : '')}
        aria-pressed=${mode === m}
        onClick=${() => setOrchestration({ mode: m })}>${label}</button>`)}
    </div>
    ${needsOrch && html`<div class="phone-orch-hint">Planner needs Assisted or Autonomous for <code>zori spawn</code>.</div>`}
  </div>`;
}
function PhoneRun({ s, parts }) {
  const [sheet, setSheet] = useState(false), [folder, setFolder] = useState(false);
  const ns = nodes(s), rows = flowRows(ns), dr = draftCount(), m = runMeta(s), rst = runStatus(s);
  const cols = Math.max(0, ...rows.map((r) => r.length));
  const { Title, FolderPicker } = parts || {};
  return html`<section class="phone-run">
    <div class="phone-run-head">
      ${Title ? html`<${Title} s=${s} />` : html`<h1>${runName(s)}</h1>`}
      <div class="pr-bar">
        <div class=${'phone-run-meta st-' + rst}><i class="dot" />
          <span class="pr-st">${s.runId ? (s.snap?.status || 'loading') : 'draft'}</span>
          ${s.runId && html`<span>· ${clock(m.elapsed)} · ${m.done}/${m.total}</span>`}
          ${!s.runId && html`<span>· ${ns.length} nodes</span>`}</div>
        ${s.runId && m.live && html`<button class="btn stop" onClick=${() => stopRun()}>Stop run</button>`}
        <button class="ib pr-more" aria-label="More run actions" onClick=${() => setSheet(true)}>···</button>
      </div>
      ${!s.runId && html`<${PhoneOrchBar} s=${s} />`}
      ${dr > 0 && html`<button class="btn go run-flow" onClick=${() => runDrafts()}><${Icon} n="play" s=${13} /> ${s.runId ? `Run ${dr} new` : `Run flow (${dr})`}</button>`}
    </div>
    <div class="pf-scroll">
      <div class="pf-dag" style=${cols > 3 ? { minWidth: `${cols * 128}px` } : null}>
        ${rows.map((r, li) => html`
          ${li > 0 && (() => { const g = busGeometry(rows[li - 1], r, ns); return g ? html`<${Bus} g=${g} />` : html`<div class="pf-gap" />`; })()}
          <div class=${'pf-row' + (r.length === 1 ? ' one' : '')}>${r.map((n) => html`<div class="pf-slot" key=${n.id}>
            <${Card} n=${n} flow sel=${s.sel[0] === n.id} spark=${s.spark?.[n.id]} onTap=${() => openPhoneNode(n.id)} /></div>`)}</div>`)}
        ${!ns.length && html`<div class="empty big">No nodes yet.<br /><span class="dim">Open Launch or ask the Planner.</span></div>`}
      </div>
    </div>
    ${sheet && html`<${RunSheet} s=${s} onClose=${() => setSheet(false)} onFolder=${() => setFolder(true)} />`}
    ${folder && FolderPicker && html`<${FolderPicker} cwd=${s.settings?.default_cwd} onSave=${(v) => saveSettings(v)} onClose=${() => setFolder(false)} />`}
  </section>`;
}
function PhoneScreen({ s, nav, parts }) {
  const top = phoneTop(nav);
  if (top?.v === 'run') return html`<${PhoneRun} s=${s} parts=${parts} />`;
  const open = (node) => { openAnalysis(node); pushPhone({ v: 'analysis', node }); };
  const openDerbyView = (node) => { openDerby(node); pushPhone({ v: 'derby', node }); };
  if (top?.v === 'node') return html`<div class="phone-panel phone-node-panel"><${NodePanel} s=${s} phone onOpenAnalysis=${open} onOpenDerby=${openDerbyView} /></div>`;
  if (top?.v === 'analysis') {
    const Analysis = parts.Analysis;
    return s.analysis?.node === top.node && html`<${Analysis} key=${top.node} s=${s} phone />`;
  }
  if (top?.v === 'derby') {
    const Derby = parts.Derby;
    return s.derby?.node === top.node && html`<${Derby} key=${top.node} s=${s} phone />`;
  }
  if (nav.tab === 'inbox') return html`<${PhoneInbox} s=${s} />`;
  if (nav.tab === 'runs') return html`<div class="phone-panel"><${Runs} s=${s} onOpenRun=${openPhoneRun} onNewCanvas=${openPhoneDraft} /></div>`;
  if (nav.tab === 'launch') return html`<div class="phone-panel"><${Pipelines} s=${s} onOpenPipeline=${openPhonePipeline} /></div>`;
  if (nav.tab === 'planner') return html`<div class="phone-panel"><${Planner} s=${s} onPlaceProposal=${(p) => { applyProposal(p); showPhoneGraph(); }}
    onOpenRun=${openPhoneRun} onEditFleet=${() => { openPhoneTab('fleet'); editFleet(); }} /></div>`;
  return html`<div class="phone-panel"><${Fleet} s=${s} /></div>`;
}

export function Phone({ s, parts }) {
  useNow(s.snap?.status === 'running');
  useEffect(() => { wirePhoneHistory(); }, []);
  const kbOpen = usePhoneKeyboard();
  const nav = normalizePhoneNav(s.m), top = phoneTop(nav), count = attention().length;
  // Discard entries whose node no longer belongs to this run.
  useEffect(() => {
    if (phoneTop(S.m) !== top) return;
    const gone = top?.v === 'node' ? !S.sel[0] || !nodes().some((n) => n.id === S.sel[0])
      : top?.v === 'analysis' ? S.analysis?.node !== top.node || !S.snap?.nodes?.[top.node]
      : top?.v === 'derby' ? S.derby?.node !== top.node || !S.snap?.nodes?.[top.node] : false;
    if (gone) {
      const next = phonePopNav(S.m);
      set({ m: next });
      replaceHist(next);
    }
  });
  return html`<div class=${'phone' + (kbOpen ? ' kb-open' : '')}>
    <${PhoneTop} s=${s} count=${count} />
    <div class="phone-body">
      ${top && html`<${BackCrumb} s=${s} nav=${nav} />`}
      <div class="phone-content"><${PhoneScreen} s=${s} nav=${nav} parts=${parts} /></div>
    </div>
    <${PhoneTabs} s=${s} nav=${nav} count=${count} />
    ${s.toast && html`<div class=${'toast t-' + s.toast.kind} key=${s.toast.at}>${s.toast.text}</div>`}
  </div>`;
}
