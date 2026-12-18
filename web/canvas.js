// The graph canvas: pan (drag background / trackpad), zoom (pinch or ⌘+wheel),
// drag cards, pull a wire from a card's ● output onto another card, drop a
// harness·model from the Fleet to materialise a node.
import { html, useRef, useEffect, useState } from './vendor/preact-htm.js';
import { S, set, useNow, select, connect, moveNodes, settleMove, nodes, edges, toast, focusNode, openAnalysis, openDerby, duplicate, rerun, removeSelected, runDrafts, stopRun, showPlanner } from './store.js';
import { Icon, STATUS, liveNode, dur, size, runSecs, firstLine, MODE_BADGE, nonBypassMode } from './icons.js';
import { W, H, relationEdges, foldedGraph } from './graph.js';

export { W, H };
export const canvasApi = { el: null, nodes: null };
export function toWorld(cx, cy) {
  const r = canvasApi.el.getBoundingClientRect(), v = S.view;
  return { x: (cx - r.left - v.x) / v.k, y: (cy - r.top - v.y) / v.k };
}
export function overCanvas(cx, cy) {
  const r = canvasApi.el?.getBoundingClientRect();
  return !!r && cx >= r.left && cx <= r.right && cy >= r.top && cy <= r.bottom;
}
const outP = (n) => [n.x + W, n.y + H / 2];
const inP = (n) => [n.x, n.y + H / 2];
const bez = ([x1, y1], [x2, y2]) => { const dx = Math.max(50, Math.abs(x2 - x1) * 0.5); return [x1, y1, x1 + dx, y1, x2 - dx, y2, x2, y2]; };
const d = (b) => `M${b[0]},${b[1]} C${b[2]},${b[3]} ${b[4]},${b[5]} ${b[6]},${b[7]}`;

function hitNode(ns, wx, wy, except) {
  return ns.find((n) => n.id !== except && wx >= n.x - 28 && wx <= n.x + W && wy >= n.y - 10 && wy <= n.y + H + 10);
}
export function fitView() {
  const ns = canvasApi.nodes ?? nodes(), r = canvasApi.el?.getBoundingClientRect();
  if (!r) return;
  if (!ns.length) return set({ view: { x: r.width / 2 - W / 2, y: r.height / 2 - H / 2, k: 1 } });
  const x0 = Math.min(...ns.map((n) => n.x)), y0 = Math.min(...ns.map((n) => n.y));
  const x1 = Math.max(...ns.map((n) => n.x + W)), y1 = Math.max(...ns.map((n) => n.y + H));
  const k = Math.max(0.4, Math.min(1.1, (r.width - 120) / (x1 - x0), (r.height - 140) / (y1 - y0)));
  set({ glide: true, view: { k, x: (r.width - (x1 - x0) * k) / 2 - x0 * k, y: (r.height - (y1 - y0) * k) / 2 - y0 * k } });
  setTimeout(() => set({ glide: false }), 380);
}
export function zoomBy(f, cx, cy) {
  const r = canvasApi.el.getBoundingClientRect(), v = S.view;
  const mx = cx == null ? r.width / 2 : cx - r.left, my = cy == null ? r.height / 2 : cy - r.top;
  const k = Math.min(2, Math.max(0.3, v.k * f));
  set({ view: { k, x: mx - (mx - v.x) * (k / v.k), y: my - (my - v.y) * (k / v.k) } });
}
export function track(onMove, onUp) {
  const mv = (e) => onMove(e), up = (e) => { removeEventListener('pointermove', mv); removeEventListener('pointerup', up); onUp(e); };
  addEventListener('pointermove', mv); addEventListener('pointerup', up);
}

function Spark({ v, st }) {
  const max = Math.max(1, ...v);
  const bars = v.length ? [...Array(Math.max(0, 44 - v.length)).fill(0), ...v] : Array(44).fill(0);
  return html`<div class=${'spark st-' + st}>${bars.map((h) => html`<i style=${{ height: `${Math.max(4, Math.round((h / max) * 100))}%` }} />`)}</div>`;
}

export function activityOf(n) {
  if (n.status === 'draft') return n.in?.trim() ? firstLine(n.in) : 'draft — write the brief, then ▶ Run';
  const q = (n.questions || []).find((x) => !x.closed && x.answer == null);
  if (q) return `asks: ${q.text}`;
  if (n.status === 'failed') return firstLine(n.stderr || n.stderr_preview) || `exit ${n.exit_code ?? '?'}`;
  if (n.status === 'running') return n.progress?.activity || 'starting…';
  if (n.status === 'pending') return (n.depends_on || []).length ? `waits for ${n.depends_on.join(', ')}` : 'queued';
  if (n.status === 'stale') return 'upstream changed — rerun stale';
  if (n.status === 'skipped') return 'skipped: an input did not complete';
  return firstLine(n.output || n.output_preview) || n.status;
}

// `flow` renders the card statically in a phone level row: no position, drag,
// ports or tool bar; a tap calls `onTap`. Desktop callers leave it off.
export function Card({ n, sel, single, target, spark, onDown, onPort, flow = false, onTap, onPickVersion, onToggleChain }) {
  const st = STATUS[n.status] || STATUS.pending;
  const view = n.task?.view, viewIcon = view === 'compare' || view === 'derby' ? view : 'fleet';
  const huskyTag = n.task?.husky
    ? html`<span class="chip card-husky" title=${n.task.husky}><${Icon} n=${viewIcon} s=${10} /><span>${n.task.husky}</span></span>`
    : viewIcon !== 'fleet' && html`<${Icon} n=${viewIcon} s=${12} />`;
  const mode = nonBypassMode(n.permission_mode ?? n.task?.permission_mode);
  const modeTag = mode && html`<span class="card-mode" title=${`Mode: ${mode} (bypass off)`}><${Icon} n="shield" s=${9} />${MODE_BADGE[mode] || mode}</span>`;
  const iterationTag = n.iteration != null && html`<span class="card-ver" title=${`iteration v${n.iteration}`}>v${n.iteration}</span>`;
  const verdictTag = n.review_verdict && html`<span class=${'card-verdict v-' + n.review_verdict.verdict} title=${n.review_verdict.summary || n.review_verdict.verdict}>${{ approved: '✓ approved', changes_requested: '↻ changes', blocked: '⊘ blocked' }[n.review_verdict.verdict] || n.review_verdict.verdict}</span>`;
  const now = useNow((liveNode(n.status) && S.snap?.status === 'running') || (n.born && Date.now() - n.born < 1200));
  const fresh = n.born && now - n.born < 1200;
  const failed = n.status === 'failed';
  const ask = (n.questions || []).some((q) => !q.closed && q.answer == null);
  const liveDevin = n.harness === 'devin' && n.status === 'running';
  const events = n.progress?.activity_events;
  const bytes = n.progress?.bytes || (!liveDevin && (n.output_len ?? n.output?.length)) || 0;
  const evs = flow
    ? { role: 'button', tabIndex: 0, onClick: () => onTap?.(n), onKeyDown: (e) => (e.key === 'Enter' || e.key === ' ') && (e.preventDefault(), onTap?.(n)) }
    : { style: { left: n.x, top: n.y }, onPointerDown: (e) => onDown(e, n), onDblClick: (e) => { e.stopPropagation(); focusNode(n.id); } };
  return html`<div class=${`card st-${n.status}${sel ? ' sel' : ''}${fresh ? ' born' : ''}${target ? ' target' : ''}${flow ? ' flow' : ''}`} ...${evs}>
    ${single && !flow && html`<div class="card-tools" onPointerDown=${(e) => e.stopPropagation()}>
      ${!n.draft && liveNode(n.status) && html`<button class="stop" title="Stop this node" onClick=${() => stopRun(n.id)}><${Icon} n="stop" s=${12} /></button>`}
      ${n.draft
        ? html`<button title="Run this node" onClick=${() => runDrafts(n.id)}><${Icon} n="play" s=${12} /></button>`
        : html`<button title="Rerun from scratch" onClick=${() => rerun(n.id)}><${Icon} n="refresh" s=${12} /></button>`}
      <button title="Chat with this agent" onClick=${() => focusNode(n.id)}><${Icon} n="steer" s=${12} /></button>
      <button title="Duplicate (try another model)" onClick=${() => duplicate(n.id)}><${Icon} n="dup" s=${12} /></button>
      ${n.task?.view === 'compare' && html`<button disabled=${n.draft} title="Open analysis" aria-label="Open analysis" onClick=${() => openAnalysis(n.id)}><${Icon} n="compare" s=${12} /></button>`}
      ${view === 'derby' && html`<button disabled=${n.draft} title="Open derby" aria-label="Open derby" onClick=${() => openDerby(n.id)}><${Icon} n="derby" s=${12} /></button>`}
      <button title="Delete (⌫)" onClick=${removeSelected}><${Icon} n="trash" s=${12} /></button>
    </div>`}
    <div class="card-top"><b class="card-title" title=${n.id}>${n.id}</b>
      <span class="badge"><${Icon} n=${st.icon} s=${11} w=${2.4} /> ${st.label}</span></div>
    ${flow
      ? html`<div class="card-sub"><span class=${'hz hz-' + n.harness}>${n.harness}</span><span class="card-model">${n.model || 'default model'}</span>${huskyTag}${modeTag}${iterationTag}${verdictTag}${n.optional ? html`<em>optional</em>` : ''}</div>`
      : html`<div class="card-sub"><span class="card-pair">${n.harness || 'no harness'} · ${n.model || 'default model'}</span>${huskyTag}${modeTag}${iterationTag}${verdictTag}${n.optional ? html` · <em>optional</em>` : ''}</div>`}
    <div class="card-metrics">
      <span><${Icon} n="clock" s=${12} /> ${dur(runSecs(n, Math.floor(now / 1000)))}</span><i />
      <span title="transcript turns"><${Icon} n="logs" s=${12} /> ${n.turns?.length ?? n.turns_count ?? 0} turns</span>
      ${liveDevin && events != null
        ? html`<i /><span title="session activity">${events} ${events === 1 ? 'event' : 'events'}</span>`
        : (!liveDevin || bytes > 0) && html`<i /><span title="output">${size(bytes)}</span>`}
      ${(n.nudges || []).length > 0 && html`<i /><span title="watchdog interventions" class="nud">⚑ ${n.nudges.length}</span>`}
    </div>
    <div class="card-act" title=${activityOf(n)}>${failed ? '>' : '▸'} ${activityOf(n)}</div>
    ${failed && html`<button class="card-retry" onPointerDown=${(e) => e.stopPropagation()} onClick=${(e) => { e.stopPropagation(); rerun(n.id); }}><${Icon} n="refresh" s=${12} /> Retry</button>`}
    ${ask && html`<span class="card-ask" title="asks you">?</span>`}
    <${Spark} v=${spark || []} st=${n.status} />
    ${!flow && html`<div class="port in" />
    <div class="port out" title="Drag to connect" onPointerDown=${(e) => onPort(e, n)} />`}
    ${n.chain && !flow && html`<div class="card-versions" onPointerDown=${(e) => e.stopPropagation()}>
      ${n.chain.versions.map((ver) => html`<button
        key=${ver.id}
        class=${`ver-pill st-${ver.status}${ver.id === n.chain.currentId ? ' on' : ''}`}
        title=${`${ver.id} (${STATUS[ver.status]?.label || ver.status}${ver.verdict ? ` · ${ver.verdict}` : ''})`}
        onClick=${(e) => { e.stopPropagation(); onPickVersion?.(n.chain.rootId, ver.id); }}
      ><i />v${ver.iteration}</button>`)}
      <button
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
    canvasApi.el = ref.current;
    const wheel = (e) => {
      e.preventDefault();
      if (e.ctrlKey || e.metaKey) return zoomBy(Math.exp(-e.deltaY * 0.01), e.clientX, e.clientY);
      set({ view: { ...S.view, x: S.view.x - e.deltaX, y: S.view.y - e.deltaY } });
    };
    ref.current.addEventListener('wheel', wheel, { passive: false });
    return () => {
      ref.current?.removeEventListener('wheel', wheel);
      if (canvasApi.el === ref.current) { canvasApi.el = null; canvasApi.nodes = null; }
    };
  }, []);

  const rawNs = nodes(s), rawEs = edges(rawNs), rawRels = relationEdges(rawNs);
  const { nodes: ns, edges: es, rels } = foldedGraph(rawNs, rawEs, rawRels, { expanded, picked });
  canvasApi.nodes = ns;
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
      if (moved) set({ view: { ...v0, x: v0.x + dx, y: v0.y + dy } });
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
    }, () => { setMoving(false); moved ? settleMove(ids) : select(n.id, add); });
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
        set({ quick: { x: w.x, y: w.y - H / 2, cx: ev.clientX, cy: ev.clientY, from: n.id } });
      }
    });
  };

  const single = s.sel.length === 1 && !moving && !link ? s.sel[0] : null;
  const now = Date.now();
  const snap = s.drag?.over && s.drag.snap && byId[s.drag.snap];
  const counts = ns.reduce((m, n) => ((m[n.status] = (m[n.status] || 0) + 1), m), {});
  const empty = !ns.length;
  return html`<div class=${'canvas' + (link ? ' linking' : '') + (s.drag?.over ? ' dropping' : '')} ref=${ref} onPointerDown=${bgDown} onDblClick=${bgDbl}
      style=${{ backgroundPosition: `${v.x}px ${v.y}px`, backgroundSize: `${22 * v.k}px ${22 * v.k}px` }}>
    <div class=${'world' + (s.glide ? ' glide' : '')} style=${{ transform: `translate(${v.x}px,${v.y}px) scale(${v.k})` }}>
      <svg class="edges" width="1" height="1">
        <defs>${['done', 'running', 'failed', 'stale', 'waiting', 'queued', 'supervising', 'pending', 'draft', 'skipped', 'stopped', 'sel'].map((k) => html`
          <marker id=${'ar-' + k} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse">
            <path d="M0,1 L9,5 L0,9 z" class=${'ah st-' + k} /></marker>`)}</defs>
        ${es.map(([a, b]) => {
          const A = byId[a], B = byId[b];
          if (!A || !B) return null;
          const bz = bez(outP(A), inP(B));
          const isSel = s.selEdge && s.selEdge[0] === a && s.selEdge[1] === b;
          const fresh = (B.newEdge?.from === a && now - B.newEdge.at < 900) || (B.born && now - B.born < 900) || (A.born && now - A.born < 900);
          const flow = B.status === 'running' && A.status === 'done';
          return html`<g key=${a + '>' + b}>
            <path class="edge-hit" d=${d(bz)} onPointerDown=${(e) => { e.stopPropagation(); set({ selEdge: [a, b], sel: [] }); }} />
            <path class=${`edge st-${A.status}${isSel ? ' sel' : ''}${fresh ? ' fresh' : ''}${flow ? ' flow' : ''}${A.draft || B.draft ? ' pend' : ''}${B.reviews === a ? ' is-review' : ''}`} d=${d(bz)}
              marker-end=${`url(#ar-${isSel ? 'sel' : A.status})`} pathLength=${fresh ? 1 : undefined} /></g>`;
        })}
        ${rels.map((r) => {
          const A = byId[r.from], B = byId[r.to];
          if (!A || !B) return null;
          return html`<path key=${r.kind + r.from + '>' + r.to} class=${'edge rel-' + (r.kind === 'continues' ? 'continues' : 'spawned')} d=${d(bez(outP(A), inP(B)))} />`;
        })}
        ${link && byId[link.from] && html`<path class=${'edge live' + (link.target ? ' ok' : '')} d=${d(bez(outP(byId[link.from]), link.target && byId[link.target] ? inP(byId[link.target]) : [link.x, link.y]))} />`}
        ${snap && html`<path class="edge live ok" d=${d(bez(outP(snap), [s.drag.wx, s.drag.wy + H / 2]))} />`}
      </svg>
      ${ns.map((n) => html`<${Card} key=${n.id} n=${n} sel=${s.sel.includes(n.id)} single=${single === n.id} spark=${s.spark[n.id]}
          target=${link?.target === n.id || snap?.id === n.id} onDown=${cardDown} onPort=${portDown}
          onPickVersion=${pickVersion} onToggleChain=${toggleChain} />`)}
    </div>
    ${!empty && html`<div class="cv-head cv-ui">
      <span>${s.runId ? 'RUN' : 'DRAFT'}</span><span>·</span><span>${ns.length} nodes</span>
      ${s.snap?.orchestration?.mode && s.snap.orchestration.mode !== 'manual' && html`<span class=${'orch-badge m-' + s.snap.orchestration.mode}>${s.snap.orchestration.mode === 'assisted' ? 'ASSISTED' : 'AUTO'}</span>`}<span>·</span>
      ${Object.entries(counts).map(([k, c]) => html`<span class=${'cnt st-' + k}><i />${c} ${STATUS[k]?.label || k}</span>`)}
      ${s.runId && rawNs.some((n) => liveNode(n.status)) && html`<button class="btn stop cv-stop" title="Stop the run — kills in-flight agents, pending nodes settle stopped" onClick=${() => stopRun()}><${Icon} n="stop" s=${11} /> Stop</button>`}
    </div>`}
    ${empty && html`<div class="cv-empty cv-ui"><div class="ce-t">An empty canvas</div>
      <div>Drag a model from <b>Fleet</b> (⌥3) and write its brief — or describe the job to the <b>Planner</b> (⌥8).</div>
      <div class="ce-b"><button class="btn" onClick=${() => set({ left: 'fleet' })}><${Icon} n="fleet" s=${13} /> Open Fleet</button>
        <button class="btn" onClick=${showPlanner}><${Icon} n="planner" s=${13} /> Ask the Planner</button></div></div>`}
    <div class="cv-zoom cv-ui">
      <button title="Zoom out" onClick=${() => zoomBy(1 / 1.2)}><${Icon} n="minus" s=${12} /></button>
      <span>${Math.round(v.k * 100)}%</span>
      <button title="Zoom in" onClick=${() => zoomBy(1.2)}><${Icon} n="plus" s=${12} /></button>
      <button title="Fit (F)" onClick=${fitView}><${Icon} n="fit" s=${12} /></button>
    </div>
    <div class="cv-hint cv-ui">${s.drag?.over
      ? (snap ? html`release → new node fed by <b>${snap.id}</b>` : 'release to drop · near a card’s output to auto-wire')
      : link ? (link.target ? html`release → <b>${link.from}</b> feeds <b>${link.target}</b>` : 'drop on a card to connect · on empty space to add a node')
      : html`drag a model from <b>Fleet</b> · pull <b>●</b> to wire · double-click to add · <b>⌘K</b> commands`}</div>
  </div>`;
}
