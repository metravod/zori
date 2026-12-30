// The graph canvas: pan (drag background / trackpad), zoom (pinch or ⌘+wheel),
// drag cards, pull a wire from a card's ● output onto another card, drop a
// harness·model from the Fleet to materialise a node.
import { html, useRef, useEffect, useState } from './vendor/preact-htm.js';
import { isCrew, toggleRecipient, crewMessageRoute, S, set, useNow, select, connect, moveNodes, settleMove, nodes, edges, toast, focusNode, openAnalysis, openDerby, duplicate, rerun, removeSelected, runDrafts, stopRun, showPlanner } from './store.js';
import { Icon, STATUS, liveNode, dur, size, runSecs, firstLine, MODE_BADGE, nonBypassMode } from './icons.js';
import {
  W, H, relationEdges, foldedGraph, graphOrientation, portOut, portIn,
  edgePath, liveEdgePath, crewLinkPath, hitNode, computeFitView, adjustViewForResize, compactModelName, sparkBars,
} from './graph.js';
import {
  openFailoverForNode, failureClassLabel, failoverVerdictLabel,
  pendingFailoverBlockers, formatPendingFailoverLabel,
} from './failover.js';

export { W, H, hitNode };
export const canvasApi = { el: null, nodes: null, orient: 'vertical', autoFitted: false };
export function toWorld(cx, cy) {
  const r = canvasApi.el.getBoundingClientRect(), v = S.view;
  return { x: (cx - r.left - v.x) / v.k, y: (cy - r.top - v.y) / v.k };
}
export function overCanvas(cx, cy) {
  const r = canvasApi.el?.getBoundingClientRect();
  return !!r && cx >= r.left && cx <= r.right && cy >= r.top && cy <= r.bottom;
}

const utf8Len = (() => {
  const enc = typeof TextEncoder !== 'undefined' ? new TextEncoder() : null;
  return (text) => (text ? (enc ? enc.encode(text).length : text.length) : 0);
})();

export function fitView() {
  const ns = canvasApi.nodes ?? nodes(), r = canvasApi.el?.getBoundingClientRect();
  const next = computeFitView(ns, r);
  if (!next) return;
  canvasApi.autoFitted = true;
  if (!ns.length) return set({ view: next });
  set({ glide: true, view: next });
  setTimeout(() => set({ glide: false }), 380);
}
export function zoomBy(f, cx, cy) {
  if (!canvasApi.el) return;
  canvasApi.autoFitted = false;
  const r = canvasApi.el.getBoundingClientRect(), v = S.view;
  const mx = cx == null ? r.width / 2 : cx - r.left, my = cy == null ? r.height / 2 : cy - r.top;
  const k = Math.min(2, Math.max(0.3, v.k * f));
  set({ view: { k, x: mx - (mx - v.x) * (k / v.k), y: my - (my - v.y) * (k / v.k) } });
}
export function resetZoom() {
  if (!canvasApi.el) return;
  canvasApi.autoFitted = false;
  const ns = canvasApi.nodes ?? nodes(), r = canvasApi.el.getBoundingClientRect();
  if (!ns.length) return set({ view: { x: r.width / 2 - W / 2, y: r.height / 2 - H / 2, k: 1 } });
  const x0 = Math.min(...ns.map((n) => n.x)), y0 = Math.min(...ns.map((n) => n.y));
  const x1 = Math.max(...ns.map((n) => n.x + W)), y1 = Math.max(...ns.map((n) => n.y + H));
  set({ glide: true, view: { k: 1, x: (r.width - (x1 - x0)) / 2 - x0, y: Math.max(94, (r.height - (y1 - y0)) / 2) - y0 } });
  setTimeout(() => set({ glide: false }), 320);
}
export function track(onMove, onUp) {
  const mv = (e) => onMove(e), up = (e) => { removeEventListener('pointermove', mv); removeEventListener('pointerup', up); onUp(e); };
  addEventListener('pointermove', mv); addEventListener('pointerup', up);
}

function Spark({ v, st }) {
  const { hasData, bars } = sparkBars(v, 44);
  return html`<div class=${'spark st-' + st + (hasData ? '' : ' is-empty')} role="img"
    aria-label=${hasData ? 'Activity history' : 'No activity samples'}
    title=${hasData ? 'Session activity (real samples)' : 'Awaiting activity'}>
    ${bars.map((ratio, idx) => html`<i key=${idx} style=${hasData
      ? { height: `${Math.max(2, Math.round(ratio * 18))}px`, opacity: ratio > 0 ? (0.46 + ratio * 0.54).toFixed(2) : '0.18' }
      : { height: '2px', opacity: '0.16' }} />`)}
  </div>`;
}

function Minimap({ ns, es, byId, sel, orient }) {
  if (!ns.length) return null;
  const x0 = Math.min(...ns.map((n) => n.x)) - 40;
  const y0 = Math.min(...ns.map((n) => n.y)) - 40;
  const x1 = Math.max(...ns.map((n) => n.x + W)) + 40;
  const y1 = Math.max(...ns.map((n) => n.y + H)) + 40;
  const jump = (n) => {
    canvasApi.autoFitted = false;
    focusNode(n.id);
    const r = canvasApi.el?.getBoundingClientRect();
    if (!r) return;
    const k = S.view.k;
    set({ glide: true, view: { k, x: r.width / 2 - (n.x + W / 2) * k, y: r.height / 2 - (n.y + H / 2) * k } });
    setTimeout(() => set({ glide: false }), 320);
  };
  return html`<div class="cv-mini cv-ui" title="Graph minimap">
    <svg viewBox=${`${x0} ${y0} ${Math.max(1, x1 - x0)} ${Math.max(1, y1 - y0)}`} width="100%" height="100%" aria-label="Graph minimap">
      ${es.map(([a, b]) => {
        const A = byId[a], B = byId[b];
        if (!A || !B) return null;
        return html`<path key=${a + '>' + b} d=${edgePath(A, B, orient, ns)} stroke="#716b90" stroke-width="8" fill="none" />`;
      })}
      ${ns.map((n) => html`<rect key=${n.id} x=${n.x} y=${n.y} width=${W} height=${H} rx="18"
        class=${'mini-n st-' + n.status + (sel.includes(n.id) ? ' sel' : '')}
        onClick=${(e) => { e.stopPropagation(); jump(n); }}><title>${n.id} (${n.status})</title></rect>`)}
    </svg>
  </div>`;
}

const VERDICT_LABEL = { approved: 'Approved', changes_requested: 'Changes requested', blocked: 'Blocked' };

export function activityOf(n) {
  if (n.status === 'draft') return n.in?.trim() ? firstLine(n.in) : 'draft — write the brief, then ▶ Run';
  const q = (n.questions || []).find((x) => !x.closed && x.answer == null);
  if (q) return `asks: ${q.text}`;
  if (n.status === 'failed') return firstLine(n.stderr || n.stderr_preview) || `exit ${n.exit_code ?? '?'}`;
  if (n.status === 'running') return n.progress?.activity || 'starting…';
  if (n.status === 'supervising') return n.progress?.activity || 'supervising…';
  if (n.status === 'waiting') return n.progress?.activity || 'waiting for response';
  if (n.status === 'pending') return (n.depends_on || []).length ? `waits for ${n.depends_on.join(', ')}` : 'queued';
  if (n.status === 'queued') return 'queued';
  if (n.status === 'stale') return 'upstream changed — rerun stale';
  if (n.status === 'skipped') return 'skipped: an input did not complete';
  if (n.status === 'stopped') return firstLine(n.output || n.output_preview) || 'stopped by user';
  const summary = firstLine(n.output || n.output_preview);
  if (summary) return summary;
  if (n.review_verdict?.verdict) {
    const lbl = VERDICT_LABEL[n.review_verdict.verdict] || n.review_verdict.verdict;
    return n.review_verdict.target ? `${lbl} · ${n.review_verdict.target}` : lbl;
  }
  return n.status;
}

export function usageLabel(metrics) {
  const tokens = metrics?.tokens;
  const count = tokens && (tokens.input || 0) + (tokens.output || 0);
  const cost = metrics?.cost_usd;
  return [tokens && `${count >= 1000 ? (count / 1000).toFixed(1) + 'k' : count} tok`,
    cost != null && '$' + cost.toFixed(cost > 0 && cost < .01 ? 4 : 2)].filter(Boolean).join(' · ');
}
export function memberStatus(n, crew) {
  const queued = crew?.queues?.[n.id]?.length || 0;
  const waiting = crew?.waiting_replies?.[n.id];
  const status = waiting ? 'waiting' : n.status === 'pending' ? (queued ? 'queued' : 'idle') : n.status;
  const activity = waiting ? `Waiting for ${waiting} ${waiting === 1 ? 'reply' : 'replies'}`
    : status === 'idle' ? 'Ready for a message' : status === 'queued' ? 'In queue' : n.draft ? 'Ready to join' : activityOf(n);
  return { status, activity, queued };
}
// Provider rate-limit badge: the harness/model pair is marked until
// `until` (unix seconds). The chip ticks itself so it disappears the moment
// the window ends even when no newer frame arrives.
function LimitBadge({ until }) {
  const active = !!until && until * 1000 > Date.now();
  const now = useNow(active);
  if (!active) return null;
  const nowSec = now ? Math.floor(now / 1000) : Math.floor(Date.now() / 1000);
  const secs = Math.max(0, until - nowSec);
  const left = secs >= 3600
    ? `${Math.floor(secs / 3600)}h${Math.floor((secs % 3600) / 60) ? ` ${Math.floor((secs % 3600) / 60)}m` : ''}`
    : secs >= 60 ? `${Math.floor(secs / 60)}m` : `${secs}s`;
  const at = new Date(until * 1000);
  const clock = `${String(at.getHours()).padStart(2, '0')}:${String(at.getMinutes()).padStart(2, '0')}`;
  return html`<span class="card-limit" title=${`Rate limited — provider resets at ${clock} (in ${left})`}>
    <${Icon} n="hourglass" s=${11} w=${2} /><span>${left}</span></span>`;
}

function MemberCard({ n, sel, linked, flow, evs, spark, nowSec, onSettings }) {
  const { status, activity, queued } = memberStatus(n, S.snap?.crew);
  const role = n.role || n.task.role;
  const ws = S.crewTrunk?.members?.find(row => row.id === n.id);
  const integrationBlocker = S.snap?.crew?.integration_blockers?.[n.id];
  const wsChip = integrationBlocker
    ? { cls: 'conflict', text: '⎇ !', title: 'integration conflict — open Workspace for details' }
    : ws?.exists && (ws.ahead > 0 || ws.behind > 0)
      ? { cls: '', text: `⎇ +${ws.ahead} −${ws.behind}`, title: `${ws.branch} · ${ws.ahead} ahead, ${ws.behind} behind` }
      : ws?.exists
        ? { cls: 'synced', text: '⎇', title: `${ws.branch} · in sync with trunk` }
        : null;
  const selected = S.crewCompose.to.includes(n.id);
  const metrics = [dur(runSecs(n, nowSec)), (n.turns_count ?? n.turns?.length ?? 0) + ' turns',
    usageLabel(n.metrics), size(n.progress?.bytes || n.output_len)].filter(Boolean).join(' · ');
  return html`<div class=${'card crew-card st-' + (status === 'idle' ? 'pending' : status) + (sel || selected ? ' sel' : '') + (linked ? ' crew-linked crew-linked-' + linked : '') + (flow ? ' flow' : '')} ...${evs}>
    <div class="card-top"><b class="card-title cut" title=${n.id}>@${n.id}</b>
      <span class="badge">${status}${queued > 0 && (status === 'queued' ? ' (' + queued + ')' : ' · +' + queued)}</span>
      ${wsChip && html`<span class=${'crew-ws ' + wsChip.cls} title=${wsChip.title}>${wsChip.text}</span>`}
      ${n.rate_limited_until && html`<${LimitBadge} until=${n.rate_limited_until} />`}
      ${!n.draft && html`<button class="crew-at" title="Toggle chat recipient" aria-label=${'Address @' + n.id}
        aria-pressed=${selected} onPointerDown=${e => e.stopPropagation()} onDblClick=${e => e.stopPropagation()}
        onClick=${e => { e.stopPropagation(); toggleRecipient(n.id); }}>@</button>`}</div>
    <div class="card-sub"><span class="card-pair cut" title=${n.model}><b class=${'hz-name hz-' + n.harness}>${n.harness}</b> / ${compactModelName(n.model)}</span>
      ${!flow && html`<button class="card-mode" aria-label=${'Settings for ' + n.id} onClick=${onSettings}><${Icon} n="sliders" s=${12} />${n.task.read_only ? 'read only' : n.permission_mode || 'settings'}</button>`}</div>
    <div class="crew-role cut" title=${role}>${role || 'No role set'}</div>
    <div class="card-act" title=${activity}><span class="cut">${activity}</span>
      ${n.resumable === false && html`<small class="crew-stateless" title="Stateless (rolling context)">stateless</small>`}</div>
    <div class="card-metrics cut" title=${metrics}>${metrics}</div>
    <${Spark} v=${spark || []} st=${n.status} />
  </div>`;
}

// `flow` renders the card statically in a phone level row: no position, drag,
// ports or tool bar; a tap calls `onTap`. Desktop callers leave it off.
export function Card({ n, sel, single, target, linked = false, pendingBlockers = [], spark, onDown, onPort, flow = false, onTap, onPickVersion, onToggleChain }) {
  const st = STATUS[n.status] || STATUS.pending;
  const view = n.task?.view, viewIcon = view === 'compare' || view === 'derby' ? view : 'fleet';
  const huskyTag = n.task?.husky
    ? html`<span class="chip card-husky" title=${`Husky: ${n.task.husky}`}><${Icon} n=${viewIcon} s=${10} /><span>${n.task.husky}</span></span>`
    : viewIcon !== 'fleet' && html`<span class="card-view-ic" title=${view}><${Icon} n=${viewIcon} s=${11} /></span>`;
  const rawMode = n.permission_mode ?? n.task?.permission_mode ?? 'bypass';
  const mode = nonBypassMode(rawMode);
  const modeTag = mode && html`<span class="card-mode" title=${`Mode: ${mode} (bypass off)`}><${Icon} n="shield" s=${9} />${MODE_BADGE[mode] || mode}</span>`;
  const compactMode = rawMode === 'accept-edits' ? 'edits' : rawMode || 'bypass';
  const modeTitle = `Settings · ${rawMode || 'bypass'}${n.task?.workspace ? ` · ${n.task.workspace}` : ''}`;
  const openSettings = (e) => { e.stopPropagation(); focusNode(n.id, 'Brief'); };
  const stopEv = (e) => e.stopPropagation();
  const desktopMode = !flow && html`<button type="button" class="card-mode"
    title=${modeTitle} aria-label=${`Settings for ${n.id} · ${rawMode || 'bypass'}`}
    onPointerDown=${stopEv} onDblClick=${stopEv}
    onClick=${openSettings}><${Icon} n=${rawMode === 'plan' ? 'shield' : 'sliders'} s=${11} /><span>${compactMode}</span></button>`;
  const iterationTag = n.iteration != null && html`<span class="card-ver" title=${`Iteration v${n.iteration}`}>v${n.iteration}</span>`;
  const verdictTag = n.review_verdict && html`<span class=${'card-verdict v-' + n.review_verdict.verdict} title=${n.review_verdict.summary || n.review_verdict.verdict}>${{ approved: '✓ approved', changes_requested: '↻ changes', blocked: '⊘ blocked' }[n.review_verdict.verdict] || n.review_verdict.verdict}</span>`;
  const optionalTag = n.optional && html`<span class="card-opt" title="Optional branch">opt</span>`;
  const now = useNow((liveNode(n.status) && S.snap?.status === 'running') || (n.born && Date.now() - n.born < 1200));
  const nowSec = now ? Math.floor(now / 1000) : undefined;
  const fresh = n.born && now - n.born < 1200;
  const failed = n.status === 'failed';
  const openQ = (n.questions || []).find((q) => !q.closed && q.answer == null);
  const failover = !isCrew() && n.status === 'waiting' ? openFailoverForNode(S.snap, n.id) : null;
  const failoverCls = failover ? failureClassLabel(failover.failure?.class) : '';
  const ask = !!openQ && !failover;
  const live = n.status === 'running';
  const liveDevin = n.harness === 'devin' && live;
  const events = n.progress?.activity_events;
  const showEvents = live && events != null;
  const bytes = live
    ? (n.progress?.bytes ?? 0)
    : (n.output_len ?? (n.output ? utf8Len(n.output) : 0) ?? n.progress?.bytes ?? 0);
  const turns = n.turns?.length ?? n.turns_count ?? 0;
  const pendingReason = !failover && n.status === 'pending' && pendingBlockers.length > 0
    ? formatPendingFailoverLabel(pendingBlockers, true) : '';
  const failedDiag = failed && (failoverVerdictLabel(n.metrics?.verdict) || failureClassLabel(n.metrics?.last_failure?.class));
  const act = failover ? (failoverCls || 'Waiting for failover')
    : pendingReason ? pendingReason
    : failedDiag ? `${failedDiag}${n.metrics?.last_failure?.summary ? ' · ' + firstLine(n.metrics.last_failure.summary) : ''}`
    : activityOf(n);
  const displayAct = act.replace(/^#+\s*/, '');
  const actIcon = failover ? 'branch' : ask ? 'bell' : failed ? 'warn' : live ? 'play' : n.status === 'pending' ? 'branch' : n.review_verdict ? 'shield' : 'chevR';
  const badgeIcon = failover ? 'branch' : st.icon;
  const badgeLabel = failover ? 'Waiting for failover' : st.label;
  const hasFlags = !!(huskyTag || verdictTag || iterationTag || optionalTag);
  const modelLabel = compactModelName(n.model);
  const fullModel = n.model || 'default model';
  const evs = flow
    ? { role: 'button', tabIndex: 0, onClick: () => onTap?.(n), onKeyDown: (e) => (e.key === 'Enter' || e.key === ' ') && (e.preventDefault(), onTap?.(n)) }
    : { style: { left: n.x, top: n.y, width: W, height: H }, onPointerDown: (e) => onDown(e, n), onDblClick: (e) => { e.stopPropagation(); focusNode(n.id); } };
  if (isCrew()) return html`<${MemberCard} n=${n} sel=${sel} linked=${linked} flow=${flow} evs=${evs} spark=${spark} nowSec=${nowSec} onSettings=${openSettings} />`;
  return html`<div class=${`card st-${n.status}${sel ? ' sel' : ''}${fresh ? ' born' : ''}${target ? ' target' : ''}${ask ? ' has-ask' : ''}${failover ? ' has-failover' : ''}${flow ? ' flow' : ''}`} ...${evs}>
    ${single && !flow && html`<div class="card-tools" onPointerDown=${stopEv}>
      ${!n.draft && liveNode(n.status) && html`<button type="button" class="stop" title="Stop this node" onClick=${() => stopRun(n.id)}><${Icon} n="stop" s=${12} /></button>`}
      ${n.draft
        ? html`<button type="button" title="Run this node" onClick=${() => runDrafts(n.id)}><${Icon} n="play" s=${12} /></button>`
        : html`<button type="button" title="Rerun from scratch" onClick=${() => rerun(n.id)}><${Icon} n="refresh" s=${12} /></button>`}
      <button type="button" title="Chat with this agent" onClick=${() => focusNode(n.id)}><${Icon} n="steer" s=${12} /></button>
      <button type="button" title="Duplicate (try another model)" onClick=${() => duplicate(n.id)}><${Icon} n="dup" s=${12} /></button>
      ${n.task?.view === 'compare' && html`<button type="button" disabled=${n.draft} title="Open analysis" aria-label="Open analysis" onClick=${() => openAnalysis(n.id)}><${Icon} n="compare" s=${12} /></button>`}
      ${view === 'derby' && html`<button type="button" disabled=${n.draft} title="Open derby" aria-label="Open derby" onClick=${() => openDerby(n.id)}><${Icon} n="derby" s=${12} /></button>`}
      <button type="button" title="Delete (⌫)" onClick=${removeSelected}><${Icon} n="trash" s=${12} /></button>
    </div>`}
    <div class="card-top"><b class="card-title" title=${n.id}>${n.id}</b>
      <span class="badge"><${Icon} n=${badgeIcon} s=${12} w=${2.3} /><span>${badgeLabel}</span></span>
      ${n.rate_limited_until && html`<${LimitBadge} until=${n.rate_limited_until} />`}</div>
    ${flow
      ? html`<div class="card-sub"><span class=${'hz hz-' + n.harness}>${n.harness}</span><span class="card-model" title=${fullModel}>${fullModel}</span>${huskyTag}${modeTag}${iterationTag}${verdictTag}${n.optional ? html`<em>optional</em>` : ''}</div>`
      : html`<div class="card-sub">
          <span class="card-pair" title=${`${n.harness || 'no harness'} / ${fullModel}`}>
            <b class=${'hz-name hz-' + (n.harness || 'none')}>${n.harness || 'no harness'}</b>
            <span class="card-div">/</span>
            <span class="card-model cut" title=${fullModel}>${modelLabel}</span>
          </span>
          ${desktopMode}
        </div>`}
    <div class="card-metrics">
      <span title="Elapsed time"><${Icon} n="clock" s=${12} /> ${dur(runSecs(n, nowSec))}</span>
      <span title="Transcript turns"><${Icon} n="logs" s=${12} /> ${turns} ${turns === 1 ? 'turn' : 'turns'}</span>
      ${showEvents
        ? html`<span title="Session activity"><${Icon} n="timebar" s=${12} /> ${events} ${events === 1 ? 'event' : 'events'}</span>`
        : (!liveDevin || bytes > 0) && html`<span title="Output size"><${Icon} n="artifacts" s=${12} /> ${size(bytes)}</span>`}
      ${(n.nudges || []).length > 0 && html`<span title="Watchdog interventions" class="nud"><${Icon} n="bell" s=${12} /> ${n.nudges.length}</span>`}
    </div>
    ${flow
      ? html`<div class="card-act" title=${act}>${failed ? '>' : '▸'} ${act}</div>
        ${failed && html`<button type="button" class="card-retry" onPointerDown=${stopEv} onClick=${(e) => { e.stopPropagation(); rerun(n.id); }}><${Icon} n="refresh" s=${12} /> Retry</button>`}`
      : html`<div class="card-act-row">
          <div class="card-act" title=${act}><${Icon} n=${actIcon} s=${12} /><span class="cut">${displayAct}</span></div>
          ${(hasFlags || failed || failover) && html`<div class="card-act-meta">
            ${hasFlags && html`<span class="card-flags">${huskyTag}${verdictTag}${iterationTag}${optionalTag}</span>`}
            ${failover && html`<button type="button" class="card-review-fo" title="Review failover" onPointerDown=${stopEv} onDblClick=${stopEv} onClick=${(e) => { e.stopPropagation(); focusNode(n.id, 'Transcript'); }}>Review failover</button>`}
            ${failed && html`<button type="button" class="card-retry" title="Retry this node" onPointerDown=${stopEv} onDblClick=${stopEv} onClick=${(e) => { e.stopPropagation(); rerun(n.id); }}><${Icon} n="refresh" s=${11} /> Retry</button>`}
          </div>`}
        </div>`}
    ${ask && html`<span class="card-ask" title=${openQ.text} aria-label="Open question">?</span>`}
    <${Spark} v=${spark || []} st=${n.status} />
    ${!flow && html`<div class="port in" />
    <div class="port out" title="Drag to connect" onPointerDown=${(e) => onPort(e, n)} />`}
    ${n.chain && !flow && html`<div class="card-versions" onPointerDown=${stopEv}>
      ${n.chain.versions.map((ver) => html`<button
        type="button"
        key=${ver.id}
        class=${`ver-pill st-${ver.status}${ver.id === n.chain.currentId ? ' on' : ''}`}
        title=${`${ver.id} (${STATUS[ver.status]?.label || ver.status}${ver.verdict ? ` · ${ver.verdict}` : ''})`}
        onClick=${(e) => { e.stopPropagation(); onPickVersion?.(n.chain.rootId, ver.id); }}
      ><i />v${ver.iteration}</button>`)}
      <button
        type="button"
        class="ver-toggle"
        title=${n.chain.expanded ? 'Fold iterations into one card' : 'Expand all iterations on canvas'}
        onClick=${(e) => { e.stopPropagation(); onToggleChain?.(n.chain.rootId); }}
      >${n.chain.expanded ? '⊟ Fold' : '⊞ All'}</button>
    </div>`}
  </div>`;
}

export function Canvas({ s }) {
  const ref = useRef();
  const [link, setLink] = useState(null);
  const [moving, setMoving] = useState(false);
  const [expanded, setExpanded] = useState(() => new Set());
  const [picked, setPicked] = useState({});
  useEffect(() => { setExpanded(new Set()); setPicked({}); }, [s.runId]);
  useEffect(() => {
    const el = ref.current;
    canvasApi.el = el;
    const wheel = (e) => {
      e.preventDefault();
      if (e.ctrlKey || e.metaKey) return zoomBy(Math.exp(-e.deltaY * 0.01), e.clientX, e.clientY);
      canvasApi.autoFitted = false;
      set({ view: { ...S.view, x: S.view.x - e.deltaX, y: S.view.y - e.deltaY } });
    };
    el.addEventListener('wheel', wheel, { passive: false });
    let lastRect = null;
    const ro = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(() => {
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return;
      const rect = { width: r.width, height: r.height };
      if (!lastRect) { lastRect = rect; return; }
      const next = adjustViewForResize(S.view, canvasApi.nodes ?? nodes(), lastRect, rect, canvasApi.autoFitted);
      if (!next) return;
      lastRect = rect;
      set({ view: next });
    }) : null;
    ro?.observe(el);
    return () => {
      ro?.disconnect();
      el?.removeEventListener('wheel', wheel);
      if (canvasApi.el === el) { canvasApi.el = null; canvasApi.nodes = null; }
    };
  }, []);

  const crew = isCrew(s);
  const rawNs = nodes(s), rawEs = crew ? [] : edges(rawNs), rawRels = crew ? [] : relationEdges(rawNs);
  const { nodes: ns, edges: es, rels } = foldedGraph(rawNs, rawEs, rawRels, { expanded, picked, isCrew: crew });
  const orient = graphOrientation(ns, es);
  canvasApi.nodes = ns;
  canvasApi.orient = orient;
  const byId = Object.fromEntries(ns.map((n) => [n.id, n])), v = s.view;

  const pickVersion = (rootId, verId) => {
    setPicked((prev) => ({ ...prev, [rootId]: verId }));
    select(verId);
  };
  const toggleChain = (rootId) => {
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(rootId)) next.delete(rootId);
      else next.add(rootId);
      return next;
    });
  };

  const bgDown = (e) => {
    if (e.button !== 0 || e.target.closest('.card, .cv-ui')) return;
    const sx = e.clientX, sy = e.clientY, v0 = { ...S.view };
    let moved = false;
    ref.current.classList.add('panning');
    track((ev) => {
      const dx = ev.clientX - sx, dy = ev.clientY - sy;
      moved = moved || Math.abs(dx) + Math.abs(dy) > 3;
      if (moved) {
        canvasApi.autoFitted = false;
        set({ view: { ...v0, x: v0.x + dx, y: v0.y + dy } });
      }
    }, () => { ref.current.classList.remove('panning'); if (!moved) set({ sel: [], selEdge: null, quick: null }); });
  };
  const bgDbl = (e) => {
    if (e.target.closest('.card, .cv-ui')) return;
    const w = toWorld(e.clientX, e.clientY);
    set({ quick: { x: w.x - W / 2, y: w.y - H / 2, cx: e.clientX, cy: e.clientY } });
  };
  const cardDown = (e, n) => {
    if (e.button !== 0 || e.target.closest('button, .port, .card-versions')) return;
    e.stopPropagation();
    const add = e.shiftKey || e.metaKey;
    const selIds = S.sel.includes(n.id) && !add ? S.sel : [n.id];
    const ids = [...new Set(selIds.flatMap((id) => {
      const card = byId[id];
      return card?.chain && !card.chain.expanded ? card.chain.ids : [id];
    }))];
    let last = [e.clientX, e.clientY], moved = false, first = true;
    track((ev) => {
      const dx = (ev.clientX - last[0]) / S.view.k, dy = (ev.clientY - last[1]) / S.view.k;
      if (!moved && Math.abs(ev.clientX - e.clientX) + Math.abs(ev.clientY - e.clientY) < 4) return;
      if (!moved) { moved = true; setMoving(true); if (!S.sel.includes(n.id)) select(n.id); }
      moveNodes(ids, dx, dy, first);
      first = false; last = [ev.clientX, ev.clientY];
    }, () => {
      setMoving(false);
      if (moved) settleMove(ids);
      else if (crew && e.shiftKey && !n.draft) toggleRecipient(n.id);
      else if (add) select(n.id, true);
      else focusNode(n.id);
    });
  };
  const portDown = (e, n) => {
    e.stopPropagation(); e.preventDefault();
    const p = toWorld(e.clientX, e.clientY);
    setLink({ from: n.id, x: p.x, y: p.y });
    let tgt = null;
    track((ev) => {
      const w = toWorld(ev.clientX, ev.clientY);
      tgt = hitNode(ns, w.x, w.y, n.id);
      setLink({ from: n.id, x: w.x, y: w.y, target: tgt?.id });
    }, async (ev) => {
      setLink(null);
      if (tgt) {
        const err = await connect(n.id, tgt.id);
        err ? toast(err, 'warn') : toast(`${n.id} → ${tgt.id}: its result now feeds ${tgt.id}`);
      } else if (overCanvas(ev.clientX, ev.clientY)) {
        const w = toWorld(ev.clientX, ev.clientY);
        set({ quick: { x: orient === 'horizontal' ? w.x : w.x - W / 2, y: orient === 'horizontal' ? w.y - H / 2 : w.y, cx: ev.clientX, cy: ev.clientY, from: n.id } });
      }
    });
  };

  const single = s.sel.length === 1 && !moving && !link ? s.sel[0] : null;
  const now = Date.now();
  const snap = s.drag?.over && s.drag.snap && byId[s.drag.snap];
  const counts = ns.reduce((m, n) => ((m[n.status] = (m[n.status] || 0) + 1), m), {});
  const empty = !ns.length;
  const snapTargetPt = snap ? (orient === 'horizontal' ? [s.drag.wx, s.drag.wy + H / 2] : [s.drag.wx + W / 2, s.drag.wy]) : null;
  const memberIds = crew ? new Set(ns.map((n) => n.id)) : null;
  const previewMsg = crew && s.crewPreviewMsg ? (s.crewCursor?.messages || []).find((m) => m.id === s.crewPreviewMsg) : null;
  const preview = previewMsg ? crewMessageRoute(previewMsg, memberIds) : { pairs: [], members: [] };
  const previewActive = !!(previewMsg && (preview.pairs.length || preview.members.length));
  const previewPairKeys = new Set(preview.pairs.map((p) => p.key));
  const previewMembers = new Set(preview.members);
  const liveCrewLinks = crew ? (s.crewLinks || []).filter((l) => byId[l.from] && byId[l.to] && !previewPairKeys.has(l.key)) : [];
  const allCrewKeys = crew ? new Set([...liveCrewLinks.map((l) => l.key), ...previewPairKeys]) : null;
  const hasCrewLinks = crew && (liveCrewLinks.length > 0 || preview.pairs.length > 0);
  return html`<div class=${`canvas orient-${orient === 'horizontal' ? 'h' : 'v'}` + (link ? ' linking' : '') + (s.drag?.over ? ' dropping' : '')} ref=${ref} onPointerDown=${bgDown} onDblClick=${bgDbl}
      style=${{ backgroundPosition: `${v.x}px ${v.y}px`, backgroundSize: `${20 * v.k}px ${20 * v.k}px` }}>
    <div class=${'world' + (s.glide ? ' glide' : '')} style=${{ transform: `translate(${v.x}px,${v.y}px) scale(${v.k})` }}>
      ${hasCrewLinks && html`<svg class="crew-links" width="1" height="1" aria-hidden="true">
        <defs>
          <marker id="crew-ah-live" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="10" markerHeight="10" markerUnits="userSpaceOnUse" orient="auto">
            <path d="M1,1.6 L9,5 L1,8.4 z" class="crew-ah" />
          </marker>
          <marker id="crew-ah-preview" viewBox="0 0 10 10" refX="8.5" refY="5" markerWidth="11" markerHeight="11" markerUnits="userSpaceOnUse" orient="auto">
            <path d="M1,1.4 L9,5 L1,8.6 z" class="crew-ah preview" />
          </marker>
        </defs>
        ${liveCrewLinks.map((l) => {
          const d = crewLinkPath(byId[l.from], byId[l.to], allCrewKeys.has(`${l.to}>${l.from}`));
          if (!d) return null;
          return html`<g key=${`${l.key}:${l.pulse}`} class=${'crew-link-g is-live' + (previewActive ? ' is-dimmed' : '')}
            data-from=${l.from} data-to=${l.to} data-pulse=${l.pulse}>
            <path class="crew-link-line" d=${d} marker-end="url(#crew-ah-live)" />
            <path class="crew-link-dot" d=${d} pathLength="1" />
          </g>`;
        })}
        ${preview.pairs.map((p) => {
          const d = crewLinkPath(byId[p.from], byId[p.to], allCrewKeys.has(`${p.to}>${p.from}`));
          if (!d) return null;
          return html`<g key=${'pv:' + p.key} class="crew-link-g is-preview" data-from=${p.from} data-to=${p.to}>
            <path class="crew-link-halo" d=${d} />
            <path class="crew-link-line" d=${d} marker-end="url(#crew-ah-preview)" />
          </g>`;
        })}
      </svg>`}
      ${!crew && html`<svg class="edges" width="1" height="1">
        <defs>${['done', 'running', 'failed', 'stale', 'waiting', 'queued', 'supervising', 'pending', 'draft', 'skipped', 'stopped', 'review', 'sel'].map((k) => html`
          <marker id=${'ar-' + k} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
            <path d="M0,1 L9,5 L0,9 z" class=${'ah st-' + k} /></marker>`)}</defs>
        ${es.map(([a, b]) => {
          const A = byId[a], B = byId[b];
          if (!A || !B) return null;
          const pathD = edgePath(A, B, orient, ns);
          const isSel = !!(s.selEdge && s.selEdge[0] === a && s.selEdge[1] === b);
          const isChosen = !isSel && (s.sel.includes(a) || s.sel.includes(b));
          const isReview = B.reviews === a;
          const fresh = (B.newEdge?.from === a && now - B.newEdge.at < 900) || (B.born && now - B.born < 900) || (A.born && now - A.born < 900);
          const flow = B.status === 'running' && (A.status === 'done' || A.status === 'running');
          const pend = !flow && (A.draft || B.draft || ['pending', 'draft', 'skipped', 'queued'].includes(B.status));
          const edgeSt = flow ? 'running' : B.status === 'failed' ? 'failed' : pend ? 'pending' : (A.status === 'done' && B.status === 'done') ? 'done' : A.status;
          const markerKey = isSel ? 'sel' : isReview ? 'review' : edgeSt;
          return html`<g key=${a + '>' + b}>
            <path class="edge-hit" d=${pathD} onPointerDown=${(e) => { e.stopPropagation(); set({ selEdge: [a, b], sel: [] }); }} />
            ${!pend && html`<path class=${`edge-halo st-${edgeSt}${isSel ? ' sel' : ''}${isChosen ? ' chosen' : ''}${flow ? ' flow' : ''}${isReview ? ' is-review' : ''}`} d=${pathD} />`}
            <path class=${`edge st-${edgeSt}${isSel ? ' sel' : ''}${isChosen ? ' chosen' : ''}${fresh ? ' fresh' : ''}${flow ? ' flow' : ''}${pend ? ' pend' : ''}${isReview ? ' is-review' : ''}`} d=${pathD}
              marker-end=${`url(#ar-${markerKey})`} pathLength=${fresh ? 1 : undefined} /></g>`;
        })}
        ${rels.map((r) => {
          const A = byId[r.from], B = byId[r.to];
          if (!A || !B) return null;
          return html`<path key=${r.kind + r.from + '>' + r.to} class=${'edge rel-' + (r.kind === 'continues' ? 'continues' : 'spawned')} d=${edgePath(A, B, orient, ns)} />`;
        })}
        ${link && byId[link.from] && html`<path class=${'edge live' + (link.target ? ' ok' : '')} d=${liveEdgePath(portOut(byId[link.from], orient), link.target && byId[link.target] ? portIn(byId[link.target], orient) : [link.x, link.y], orient)} />`}
        ${snap && html`<path class="edge live ok" d=${liveEdgePath(portOut(snap, orient), snapTargetPt, orient)} />`}
      </svg>`}
      ${ns.map((n) => html`<${Card} key=${n.id} n=${n} sel=${s.sel.includes(n.id)} single=${single === n.id} spark=${s.spark[n.id]}
          pendingBlockers=${crew ? [] : pendingFailoverBlockers(n.id, rawNs, s.snap)}
          linked=${crew && previewActive && previewMembers.has(n.id) ? (previewMsg.author === n.id ? 'from' : 'to') : false}
          target=${link?.target === n.id || snap?.id === n.id} onDown=${cardDown} onPort=${crew ? null : portDown}
          onPickVersion=${pickVersion} onToggleChain=${toggleChain} />`)}
    </div>
    ${!crew && !empty && html`<div class="cv-head cv-ui">
      <span>${s.runId ? 'RUN' : 'DRAFT'}</span><span>·</span><span>${ns.length} nodes</span>
      ${s.snap?.orchestration?.mode && s.snap.orchestration.mode !== 'manual' && html`<span class=${'orch-badge m-' + s.snap.orchestration.mode}>${s.snap.orchestration.mode === 'assisted' ? 'ASSISTED' : 'AUTO'}</span>`}<span>·</span>
      ${Object.entries(counts).map(([k, c]) => html`<span class=${'cnt st-' + k}><i />${c} ${STATUS[k]?.label || k}</span>`)}
      ${s.runId && rawNs.some((n) => liveNode(n.status)) && html`<button type="button" class="btn stop cv-stop" title="Stop the run — kills in-flight agents, pending nodes settle stopped" onClick=${() => stopRun()}><${Icon} n="stop" s=${11} /> Stop</button>`}
    </div>`}
    ${crew && empty && html`<div class="cv-empty cv-ui"><div class="ce-t">Build your crew</div>
      <div>Add a member or drag a model from Fleet.</div></div>`}
    ${!crew && empty && html`<div class="cv-empty cv-ui"><div class="ce-t">An empty canvas</div>
      <div>Drag a model from <b>Fleet</b> (⌥3) and write its brief — or describe the job to the <b>Planner</b> (⌥8).</div>
      <div class="ce-b"><button type="button" class="btn" onClick=${() => set({ left: 'fleet', railCollapsed: false })}><${Icon} n="fleet" s=${13} /> Open Fleet</button>
        <button type="button" class="btn" onClick=${showPlanner}><${Icon} n="planner" s=${13} /> Ask the Planner</button></div></div>`}
    <div class="cv-zoom cv-ui">
      <button type="button" title="Zoom out" aria-label="Zoom out" onClick=${() => zoomBy(1 / 1.2)}><${Icon} n="minus" s=${12} /></button>
      <button type="button" class="cv-zoom-pct" title="Actual size (100%)" onClick=${resetZoom}>${Math.round(v.k * 100)}%</button>
      <button type="button" title="Zoom in" aria-label="Zoom in" onClick=${() => zoomBy(1.2)}><${Icon} n="plus" s=${12} /></button>
      <button type="button" title="Fit (F)" aria-label="Fit graph" onClick=${fitView}><${Icon} n="fit" s=${12} /></button>
    </div>
    <${Minimap} ns=${ns} es=${es} byId=${byId} sel=${s.sel} orient=${orient} />
    <div class="cv-hint cv-ui">${crew ? 'Shift-click to address · Double-click empty space to add' : s.drag?.over
      ? (snap ? html`release → new node fed by <b>${snap.id}</b>` : 'release to drop · near a card’s output to auto-wire')
      : link ? (link.target ? html`release → <b>${link.from}</b> feeds <b>${link.target}</b>` : 'drop on a card to connect · on empty space to add a node')
      : html`drag a model from <b>Fleet</b> · pull <b>●</b> to wire · double-click to add · <b>⌘K</b> commands`}</div>
  </div>`;
}
