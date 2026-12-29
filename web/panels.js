import { html, useState, useEffect, useLayoutEffect, useMemo, useRef } from './vendor/preact-htm.js';
import { S, set, select, focusNode, addNode, attention, answer, api, rerun, rerunStale, steer, openAnalysis, openDerby, toast, updateDraft, disconnect, plannerSend, repairProposal, applyProposal, runProposal, rejectProposal, activePlannerProposal, proposalStatus, effectiveProposal, setProposalNodeOverride,
  useNow, openRun, newCanvas, openPipeline, savePipeline, refreshPipelines, loadModels, editFleet, toggleFleetModel, saveFleet, editHuskies, saveHuskies, runDrafts, retryOn, updatePendingNode, nodes, openChat, plannerNode, stopRun, approveAction, rejectAction, retryNodeDetail } from './store.js';
import { canvasApi, toWorld, overCanvas, track, H, W } from './canvas.js';
import { isBatchAction, batchActionView } from './store.js';
import { nearestOut, freeSpot, STEP_X, STEP_Y } from './graph.js';
import { effectiveHuskies, HarnessSheet, validateHuskyDraft } from './husky.js';
import { Icon, STATUS, liveNode, dur, clock, size, nowSecs, runSecs, firstLine } from './icons.js';
import { CrewInspector } from './crew.js';
import { isCrew, saveMember, validMemberId, crewAction, removeSelected, showCrewChat } from './store.js';
import { PhoneDrawer, Reply, ServerArtifactPreview, DialogueComposer, Transcript, Report, AskCard, TurnBlock, TranscriptSkeleton, DetailLoadError, useFollowTail, useSheetFocus, nodeMetrics, attemptNote, composerState, FOLD_CHARS, pad } from './node-transcript.js';
import { resolveNodeTab, filterFlowsForSection, flowMode } from './desktop.js';
import { showZymi } from './zymi.js';
import {
  FailoverDecisionCard, FailedContinueBox, SkippedRepairBox,
  openFailoverForNode, pendingFailoverBlockers, formatPendingFailoverLabel,
} from './failover.js';

export { Transcript };

const Head = ({ title, children }) => html`<div class="ph"><span class="ph-t">${title}</span><span class="ph-a">${children}</span></div>`;
const Dot = ({ st }) => html`<i class=${'dot st-' + st} />`;
const runSt = (s) => ({ completed: 'done', failed: 'failed', running: 'running', created: 'pending' }[s] || s);
const ago = (t) => { const s = nowSecs() - t; return s < 60 ? 'now' : s < 3600 ? `${Math.floor(s / 60)}m ago` : s < 86400 ? `${Math.floor(s / 3600)}h ago` : `${Math.floor(s / 86400)}d ago`; };

// ── left: Runs ─────────────────────────────────────────────────────────────
export function Runs({ s, onOpenRun = openRun, onNewCanvas = newCanvas }) {
  const [q, setQ] = useState('');
  const runs = s.runs.filter((r) => r.kind !== 'chat' && !r.chat_title && `${r.flow_name} ${r.run_id}`.includes(q));
  return html`<${Head} title="Runs"><button title="New canvas" class="ib" onClick=${onNewCanvas}><${Icon} n="plus" /></button><//>
    <div class="pad"><input class="inp" placeholder="filter runs…" value=${q} onInput=${(e) => setQ(e.target.value)} /></div>
    <div class="list">
      <div class=${'row' + (!s.runId ? ' cur' : '')} onClick=${onNewCanvas}><div class="row-t"><${Icon} n="plus" s=${13} /> New canvas</div><div class="row-s">compose a flow, then ▶ Run</div></div>
      ${runs.map((r) => html`
      <div class=${'row' + (r.run_id === s.runId ? ' cur' : '')} onClick=${() => onOpenRun(r.run_id)}>
        <div class="row-t"><${Dot} st=${runSt(r.status)} /> ${r.flow_name}</div>
        <div class="row-s">${r.status} · ${r.nodes} nodes · ${ago(r.activity_at ?? r.updated_at)}</div>
      </div>`)}
      ${!runs.length && html`<div class="empty">no runs yet</div>`}</div>`;
}

// ── left: Pipelines (saved pipeline flows) ─────────────────────────────────
export function Pipelines({ s, onOpenPipeline = openPipeline, title = 'Templates' }) {
  const flows = filterFlowsForSection(s.pipelines, 'pipelines');
  return html`<${Head} title=${title}><button class="ib" title="Refresh" onClick=${refreshPipelines}><${Icon} n="refresh" /></button>
      <button class="ib" title="Save the canvas as a pipeline" onClick=${savePipeline}><${Icon} n="plus" /></button><//>
    <div class="list">${flows.map((p) => {
      const broken = flowMode(p) === null;
      return html`<div class=${'row' + (s.pipelinePath === p.path && !s.runId ? ' cur' : '')} onClick=${() => onOpenPipeline(p.path)}
        title=${broken ? `${p.path} — could not parse YAML` : p.path}>
        <div class="row-t"><${Icon} n="pipelines" s=${13} /> ${p.name.replace(/\.ya?ml$/, '')}${broken && html` <span class="flow-warn" title="Could not parse flow YAML" aria-label="Unparseable YAML">⚠</span>`}</div>
        <div class="row-s">${ago(p.modified)}</div>
      </div>`;
    })}
      ${!flows.length && html`<div class="empty">nothing saved yet — compose a canvas and press +</div>`}</div>`;
}

// ── left: Fleet (harness × model, draggable onto the canvas) ───────────────
export function fleetDrag(e, harness, model) {
  trackFleet(e, { harness, model }, () => addCentered(harness, model),
    (drop) => addNode({ harness, model, ...drop }));
}
function trackFleet(e, label, onTap, onDrop) {
  if (e.button !== 0) return;
  e.preventDefault();
  const sx = e.clientX, sy = e.clientY;
  let moved = false;
  track((ev) => {
    moved = moved || Math.hypot(ev.clientX - sx, ev.clientY - sy) > 4;
    if (!moved) return;
    const over = overCanvas(ev.clientX, ev.clientY);
    let wx = 0, wy = 0, snap = null;
    if (over) {
      const w = toWorld(ev.clientX, ev.clientY);
      wx = Math.round((w.x - W / 2) / 10) * 10; wy = Math.round((w.y - H / 2) / 10) * 10;
      const orient = canvasApi.orient || 'vertical';
      if (!isCrew()) snap = nearestOut(nodes(), orient === 'horizontal' ? wx : wx + W / 2, orient === 'horizontal' ? wy + H / 2 : wy, orient)?.id || null;
    }
    set({ drag: { ...label, cx: ev.clientX, cy: ev.clientY, over, wx, wy, snap } });
  }, () => {
    const dr = S.drag;
    set({ drag: null });
    if (!moved) return onTap();
    if (dr?.over) onDrop({ x: dr.wx, y: dr.wy, from: dr.snap });
  });
}
export function addCentered(harness, model) {
  return addNode({ harness, model, ...centeredDrop() });
}
function centeredDrop() {
  const from = S.sel.length === 1 ? nodes().find((n) => n.id === S.sel[0]) : null;
  if (!canvasApi.el || canvasApi.el.isConnected === false) {
    const y = freeSpot(nodes(), 0, 0);
    return { x: 0, y, from: from?.id };
  }
  const r = canvasApi.el.getBoundingClientRect();
  const c = toWorld(r.left + r.width / 2, r.top + r.height / 2);
  const orient = canvasApi.orient || 'vertical';
  return from
    ? (orient === 'horizontal' ? { x: from.x + STEP_X, y: from.y, from: from.id } : { x: from.x, y: from.y + STEP_Y, from: from.id })
    : { x: Math.round(c.x - W / 2), y: Math.round(c.y - H / 2) };
}
function FleetItem({ h, m, star, editing, busy, unavailable }) {
  const pair = html`<span class=${'hz hz-' + h}>${h}</span><span class="fl-m">${m || 'default model'}</span>`;
  const label = `${h} · ${m}${unavailable ? ' (harness unavailable)' : ''}`;
  if (editing) return html`<button class="fl fleet-choice" title=${label} aria-label=${label} aria-pressed=${!!star}
      disabled=${busy} onClick=${() => toggleFleetModel(h, m)}>
    <${Icon} n=${star ? 'check' : 'plus'} s=${13} />${pair}
    ${unavailable && html`<${Icon} n="warn" s=${13} />`}</button>`;
  return html`<div class="fl" onPointerDown=${(e) => fleetDrag(e, h, m)} title="Drag onto the canvas · click to add after the selection">
    <${Icon} n="grip" s=${12} w=${3} cls="grip" />${pair}
    ${star && html`<${Icon} n="star" s=${11} cls="star" />`}</div>`;
}
function FleetGroup({ h, s, q }) {
  const [open, setOpen] = useState(false);
  const list = s.models[h.id];
  useEffect(() => { if ((open || q) && h.supports_model) loadModels(h.id); }, [open, !!q]);
  const models = (list?.models || []).filter((m) => `${h.id} ${m}`.includes(q));
  if (q && !h.id.includes(q) && !models.length) return null;
  const editing = s.fleetDraft !== null;
  const expanded = open || !!q;
  const modelRow = (m) => html`<${FleetItem} key=${m} h=${h.id} m=${m} editing=${editing} busy=${s.fleetBusy}
    star=${s.fleetDraft?.some((f) => f.harness === h.id && f.model === m)} />`;
  const otherModels = models.filter((m) => m !== list?.default || q);
  return html`<div class="grp fleet-group">
      <button class="g-click" aria-expanded=${expanded} onClick=${() => setOpen(!open)}>
        <${Icon} n=${expanded ? 'chevD' : 'chevR'} s=${11} /> ${h.id}</button>
      ${list?.models && html`<span class="dim">${list.models.length}</span>`}
      ${expanded && h.supports_model && html`<button class="ib sm" title="Refresh the model list" onClick=${() => loadModels(h.id, true)}><${Icon} n="refresh" s=${11} /></button>`}</div>
    ${expanded && (!h.supports_model
      ? html`<${FleetItem} h=${h.id} m=${null} />`
      : list?.loading ? html`<div class="empty sm">listing models…</div>`
      : list?.error ? html`<div class="empty sm err">${list.error}</div>`
      : html`${list?.default && !q && modelRow(list.default)}
          ${(editing ? otherModels : otherModels.slice(0, q ? 40 : 25)).map(modelRow)}`)}`;
}
function FleetModels({ s, tabs }) {
  const [q, setQ] = useState('');
  const editing = s.fleetDraft !== null;
  const agents = s.harnesses.filter((h) => h.is_agent && (!editing || h.supports_model));
  const utils = s.harnesses.filter((h) => !h.is_agent && h.id.includes(q));
  const starred = (s.fleetDraft ?? s.fleet).filter((f) => `${f.harness} ${f.model}`.includes(q));
  return html`<${Head} title="Fleet">
    ${editing ? html`<button class="btn" disabled=${s.fleetBusy} onClick=${() => set({ fleetDraft: null })}>Cancel</button>
      <button class="btn pri" disabled=${s.fleetBusy} onClick=${saveFleet}>${s.fleetBusy ? 'Saving…' : 'Save fleet'}</button>`
      : html`<button class="btn" disabled=${s.fleetBusy || !s.harnesses.length} onClick=${editFleet}>${s.fleetBusy ? 'Loading…' : 'Edit fleet'}</button>`}<//>
    ${tabs}
    <div class="pad"><input class="inp" placeholder="harness or model…" value=${q} onInput=${(e) => setQ(e.target.value)} /></div>
    <div class="list">
      ${starred.length > 0 && html`<div class="grp">Your fleet</div>${starred.map((f) => html`<${FleetItem}
        key=${JSON.stringify([f.harness, f.model])} h=${f.harness} m=${f.model} star editing=${editing} busy=${s.fleetBusy}
        unavailable=${!agents.some((h) => h.id === f.harness)} />`)}`}
      ${agents.map((h) => html`<${FleetGroup} key=${h.id} h=${h} s=${s} q=${q} />`)}
      ${!editing && utils.length > 0 && html`<div class="grp">Utility</div>${utils.map((h) => html`<${FleetItem} h=${h.id} m=${null} />`)}`}
    </div>
    <div class="foot-hint">${editing ? 'Select the models to include, then save.' : 'Drag a model onto the canvas to add a node.'}</div>`;
}

function HuskyForm({ s, initial, otherNames, lockName, onApply, onCancel }) {
  const [draft, setDraft] = useState(initial);
  const [args, setArgs] = useState(JSON.stringify(initial.args || []));
  const [env, setEnv] = useState(JSON.stringify(initial.env || {}, null, 2));
  const [error, setError] = useState('');
  const connector = s.harnesses.find((item) => item.id === draft.harness);
  const models = s.models[draft.harness]?.models || [];
  useEffect(() => {
    if (connector?.supports_model) loadModels(connector.id);
  }, [connector?.id]);
  const change = (patch) => { setDraft({ ...draft, ...patch }); setError(''); };
  const apply = (e) => {
    e.preventDefault();
    let parsedArgs, parsedEnv;
    try { parsedArgs = JSON.parse(args); } catch { return setError('Arguments must be a JSON array of strings'); }
    try { parsedEnv = JSON.parse(env); } catch { return setError('Environment must be a JSON object with string values'); }
    const husky = { ...draft, args: parsedArgs, env: parsedEnv };
    const invalid = validateHuskyDraft(husky, s.harnesses, otherNames);
    if (invalid) return setError(invalid);
    onApply(husky);
  };
  return html`<form class="husky-form" onSubmit=${apply}>
    <label>Name <input class="inp" required readOnly=${lockName} value=${draft.name} onInput=${(e) => change({ name: e.target.value })} /></label>
    <label>Description <input class="inp" value=${draft.description || ''} onInput=${(e) => change({ description: e.target.value || null })} /></label>
    <label>Harness <select class="inp" value=${draft.harness || ''} onChange=${(e) => change({ harness: e.target.value || null, model: null })}>
      <option value="">None</option>
      ${s.harnesses.filter((item) => item.is_agent).map((item) => html`<option value=${item.id} key=${item.id}>${item.id}</option>`)}
    </select></label>
    ${connector?.supports_model && html`<label>Model <input class="inp" list="husky-models" value=${draft.model || ''} placeholder="Default model"
      onInput=${(e) => change({ model: e.target.value || null })} />
      <datalist id="husky-models">${models.map((m) => html`<option value=${m} key=${m} />`)}</datalist></label>`}
    <label>Working directory <input class="inp" value=${draft.cwd || ''} placeholder="~/project" onInput=${(e) => change({ cwd: e.target.value || null })} /></label>
    <label>Skills <textarea class="inp ta" rows="2" placeholder="One name per line" defaultValue=${(draft.skills || []).join('\n')}
      onInput=${(e) => change({ skills: e.target.value.split('\n').map((name) => name.trim()).filter(Boolean) })} /></label>
    <label>Expected output <textarea class="inp ta" rows="2" value=${draft.out || ''} onInput=${(e) => change({ out: e.target.value || null })} /></label>
    <label>Arguments (JSON) <textarea class="inp ta" rows="2" value=${args} onInput=${(e) => { setArgs(e.target.value); setError(''); }} /></label>
    <label>Environment (JSON) <textarea class="inp ta" rows="2" value=${env} onInput=${(e) => { setEnv(e.target.value); setError(''); }} /></label>
    <label>View <select class="inp" value=${draft.view || ''} onChange=${(e) => change({ view: e.target.value || null })}>
      <option value="">Default</option><option value="compare">Compare</option><option value="derby">Derby</option>
    </select></label>
    ${error && html`<div class="husky-error" role="alert">${error}</div>`}
    <div class="row-in"><button type="button" class="btn" onClick=${onCancel}>Cancel</button><button class="btn pri" type="submit">Apply</button></div>
  </form>`;
}

function chosenDrop(husky, drop) {
  if (!['compare', 'derby'].includes(husky.view) || S.sel.length < 2) return drop;
  const selected = nodes().filter((node) => S.sel.includes(node.id));
  if (selected.length < 2) return drop;
  const orient = canvasApi.orient || 'vertical';
  if (orient === 'horizontal') {
    const ys = selected.map((node) => node.y);
    return {
      x: Math.max(...selected.map((node) => node.x)) + STEP_X,
      y: Math.round((Math.min(...ys) + Math.max(...ys)) / 2),
      depends_on: selected.map((node) => node.id),
    };
  }
  const xs = selected.map((node) => node.x);
  return {
    x: Math.round((Math.min(...xs) + Math.max(...xs)) / 2),
    y: Math.max(...selected.map((node) => node.y)) + STEP_Y,
    depends_on: selected.map((node) => node.id),
  };
}
function materializeHusky(husky, drop, pair = {}) {
  const id = addNode({ ...drop, ...pair, husky });
  if (S.narrow && id) import('./phone.js').then(({ openPhoneNode }) => openPhoneNode(id));
}

function FleetHuskies({ s, tabs }) {
  const [editor, setEditor] = useState(null);
  const [pending, setPending] = useState(null);
  const editing = s.huskyDraft !== null;
  const personal = s.huskyDraft ?? s.huskies;
  const huskies = effectiveHuskies(personal, s.builtinHuskies);
  const begin = (husky) => {
    const { builtin, overridesBuiltin, ...preset } = husky;
    setEditor({ original: builtin ? null : preset.name, initial: preset, lockName: !!builtin });
  };
  const stage = (husky) => {
    const next = [...personal];
    const index = next.findIndex((item) => item.name === editor.original);
    if (index < 0) next.push(husky);
    else next[index] = husky;
    set({ huskyDraft: next, huskyError: null });
    setEditor(null);
  };
  const dropHusky = (husky, location) => {
    const drop = chosenDrop(husky, location);
    if (husky.harness) materializeHusky(husky, drop);
    else setPending({ husky, drop });
  };
  const form = editor && html`<${HuskyForm} key=${editor.initial.name} s=${s} initial=${editor.initial}
    otherNames=${personal.filter((h) => h.name !== editor.original).map((h) => h.name)} lockName=${editor.lockName}
    onApply=${stage} onCancel=${() => setEditor(null)} />`;
  return html`
    <${Head} title="Fleet">
      ${editing ? html`<button class="btn" disabled=${s.fleetBusy} onClick=${() => { setEditor(null); set({ huskyDraft: null, huskyError: null }); }}>Cancel</button>
        <button class="btn pri" disabled=${s.fleetBusy || !!editor} onClick=${saveHuskies}>${s.fleetBusy ? 'Saving…' : 'Save fleet'}</button>`
        : html`<button class="btn" disabled=${s.fleetBusy || !s.hostLoaded} onClick=${editHuskies}>Edit fleet</button>`}<//>
    ${tabs}
    <div class="list husky-list">
      ${s.huskyError && html`<div class="husky-error" role="alert">${s.huskyError}</div>`}
      ${huskies.map((husky) => {
        const harness = husky.harness;
        const pair = harness ? [harness, husky.model].filter(Boolean).join(' · ') : 'no harness';
        const onTap = () => dropHusky(husky, centeredDrop());
        const onPointerDown = (e) => {
          if (!s.narrow && !editing) trackFleet(e, { harness: husky.name, model: pair }, onTap, (drop) => dropHusky(husky, drop));
        };
        const onClick = (e) => {
          if (editing) { if (!husky.builtin) begin(husky); }
          else if (s.narrow || e.detail === 0) onTap();
        };
        return html`<div class="husky-item" key=${husky.name}>
          <button class=${'fl husky-preset' + (editing ? ' fleet-choice' : '')} disabled=${s.fleetBusy || (editing && husky.builtin)}
            title=${husky.description || husky.name} onPointerDown=${onPointerDown} onClick=${onClick}>
            <${Icon} n=${['compare', 'derby'].includes(husky.view) ? husky.view : 'fleet'} s=${15} />
            <span class="husky-copy">
              <span class="husky-title"><strong>${husky.name}</strong>
                ${husky.builtin && html`<span class="dim">built-in</span>`}
                ${husky.overridesBuiltin && html`<span class="dim">overrides built-in</span>`}</span>
              <span><span class=${harness ? 'hz hz-' + harness : 'husky-no-harness'}>${pair}</span>
                ${husky.view && html`<span class="husky-view">view ${husky.view}</span>`}</span>
              ${husky.description && html`<span class="husky-detail">${husky.description}</span>`}
              ${husky.skills?.length > 0 && html`<span class="husky-detail">Skills · ${husky.skills.join(', ')}</span>`}
            </span>
          </button>
          ${editing && html`<div class="husky-edit-actions">
            ${husky.builtin ? html`<button class="btn" disabled=${s.fleetBusy} onClick=${() => begin(husky)}>Customize</button>`
              : html`<button class="btn" disabled=${s.fleetBusy} onClick=${() => {
                if (editor?.initial.name === husky.name) setEditor(null);
                set({ huskyDraft: personal.filter((item) => item.name !== husky.name), huskyError: null });
              }}>${husky.overridesBuiltin ? 'Reset to built-in' : 'Delete'}</button>`}
          </div>`}
          ${editor?.initial.name === husky.name && form}
        </div>`;
      })}
      ${editing && html`<div class="pad">
        <button class="btn" disabled=${s.fleetBusy} onClick=${() => setEditor({ original: null, initial: { name: '' } })}><${Icon} n="plus" s=${13} /> New husky</button>
        ${editor?.initial.name === '' && form}
      </div>`}
    </div>
    ${!editing && !s.narrow && html`<div class="foot-hint">Drag a husky onto the canvas to add a node.</div>`}
    ${pending && html`<${HarnessSheet} husky=${pending.husky} fleet=${s.fleet}
      onCancel=${() => setPending(null)}
      onOpenModels=${() => { setPending(null); set({ fleetTab: 'models' }); }}
      onUse=${(pair) => { materializeHusky(pending.husky, pending.drop, pair); setPending(null); }} />`}`;
}

export function Fleet({ s }) {
  const tabs = html`<div class="fleet-tabs" role="group" aria-label="Fleet">
    ${[['models', 'Harness'], ['huskies', 'Huskies']].map(([key, label]) => html`
      <button class=${'btn' + (s.fleetTab === key ? ' on' : '')} aria-pressed=${s.fleetTab === key}
        onClick=${() => set({ fleetTab: key })}>${label}</button>`)}
  </div>`;
  return s.fleetTab === 'huskies' ? html`<${FleetHuskies} s=${s} tabs=${tabs} />` : html`<${FleetModels} s=${s} tabs=${tabs} />`;
}

// ── left: Artifacts ────────────────────────────────────────────────────────
export function Artifacts({ s }) {
  const ns = Object.values(s.snap?.nodes || {}).filter((n) => (n.output_len ?? n.output?.length ?? 0) > 0);
  return html`<${Head} title="Artifacts" />
    ${s.snap?.out_dir && html`<div class="pad"><div class="row-s path" title="click to copy" onClick=${() => { navigator.clipboard?.writeText(s.snap.out_dir); toast('Run dir copied'); }}>${s.snap.out_dir}</div></div>`}
    <div class="list">${ns.map((n) => html`<div class="row" onClick=${() => focusNode(n.id)}>
      <div class="row-t"><${Icon} n="artifacts" s=${13} /> ${n.id}</div>
      <div class="row-s">${size(n.output_len ?? n.output?.length ?? 0)} · ${firstLine(n.output || n.output_preview).slice(0, 60)}</div></div>`)}
      ${!ns.length && html`<div class="empty">${s.runId ? 'no outputs yet' : 'open a run to see its outputs'}</div>`}</div>`;
}

// ── bottom: Timeline ───────────────────────────────────────────────────────
export function syncTimelineScroll(lanes, names) {
  if (!lanes || !names) return false;
  const transform = `translateY(${-lanes.scrollTop}px)`;
  if (names.style.transform === transform) return false;
  names.style.transform = transform;
  return true;
}
export function Timeline({ s, onSelectNode = select }) {
  const tick = useNow(s.snap?.status === 'running');
  const at = () => (tick ? Math.floor(tick / 1000) : nowSecs());
  const t = s.timeline, ns = nodes(s).filter((n) => !n.draft).sort((a, b) => a.y - b.y || a.x - b.x);
  const namesRef = useRef(), lanesRef = useRef();
  const syncNames = () => syncTimelineScroll(lanesRef.current, namesRef.current);
  useEffect(() => { syncNames(); });
  const wheelNames = (e) => {
    const lanes = lanesRef.current;
    if (!lanes) return;
    e.preventDefault();
    lanes.scrollLeft += e.deltaX;
    lanes.scrollTop += e.deltaY;
    syncNames();
  };
  const starts = ns.flatMap((n) => [n.queued_at, ...(n.attempts || []).map((a) => a.queued_at ?? a.started_at)]).filter((x) => x != null);
  const t0 = starts.length ? Math.min(...starts) : (s.snap?.created_at || at());
  const tnow = s.snap?.status === 'running' ? at() : Math.max(t0 + 10, s.snap?.updated_at || t0);
  const win = Math.max(60, tnow - t0) * 1.04, pct = (sec) => `${(sec / win) * 100}%`;
  const step = [10, 30, 60, 120, 300, 600, 1800, 3600].find((x) => win / x <= 10 * t.zoom) || 3600;
  const opt = (k, label) => html`<label class="ck"><input type="checkbox" checked=${t[k]} onChange=${() => set({ timeline: { ...t, [k]: !t[k] } })} />${label}</label>`;
  if (!s.runId) return html`<${Head} title="Attempts timeline" /><div class="empty">open a run to see its attempts</div>`;
  return html`<${Head} title="Attempts timeline">${opt('attempts', 'Attempts')}${opt('nudges', 'Watchdog')}
      <span class="zm"><button class="ib" onClick=${() => set({ timeline: { ...t, zoom: Math.max(1, t.zoom / 1.5) } })}><${Icon} n="minus" s=${12} /></button>${Math.round(t.zoom * 100)}%<button class="ib" onClick=${() => set({ timeline: { ...t, zoom: t.zoom * 1.5 } })}><${Icon} n="plus" s=${12} /></button></span><//>
    <div class="tl">
      <div class="tl-names" onWheel=${wheelNames}><div class="tl-hd">Node (${ns.length})</div><div class="tl-names-inner" ref=${namesRef}>${ns.map((n) => html`
        <div class=${'tl-n' + (s.sel.includes(n.id) ? ' sel' : '')} onClick=${() => onSelectNode(n.id)}><${Dot} st=${n.status} />${n.id}</div>`)}</div></div>
      <div class="tl-scroll" ref=${lanesRef} onScroll=${syncNames}><div class="tl-body" style=${{ width: `${t.zoom * 100}%` }}>
        <div class="tl-hd tl-ticks">${Array.from({ length: Math.floor(win / step) + 1 }, (_, i) => html`<span style=${{ left: pct(i * step) }}>${clock(i * step)}</span>`)}</div>
        ${Array.from({ length: Math.floor(win / step) + 1 }, (_, i) => html`<i class="tl-grid" style=${{ left: pct(i * step) }} />`)}
        ${ns.map((n) => html`<div class=${'tl-lane' + (s.sel.includes(n.id) ? ' sel' : '')} onClick=${() => onSelectNode(n.id)}>
          ${t.attempts && (n.attempts || []).map((a, i, attempts) => {
            const end = a.ended_at ?? tnow, executionEnd = a.execution_ended_at ?? end;
            const outcome = a.status || 'running', verdict = a.verdict || outcome;
            const waitingEnd = a.waiting_ended_at ?? attempts[i + 1]?.queued_at ?? attempts[i + 1]?.started_at ?? n.finished_at ?? tnow;
            const phase = (kind, from, to) => to > from && html`<div class=${'bar st-' + kind} title=${`#${i + 1} ${kind} · ${dur(to - from)}`} style=${{ left: pct(from - t0), width: pct(to - from) }} />`;
            return html`
              ${a.queued_at != null && phase('queued', a.queued_at, a.started_at)}
              <div class=${'bar st-' + outcome} title=${`#${i + 1} execution · ${dur(executionEnd - a.started_at)} · ${verdict}`} style=${{ left: pct(a.started_at - t0), width: pct(Math.max(1, executionEnd - a.started_at)) }}>
                <span>#${i + 1} ${dur(executionEnd - a.started_at)}</span></div>
              ${phase('supervising', executionEnd, end)}
              ${outcome === 'waiting' && phase('waiting', end, waitingEnd)}`;
          })}
          ${t.attempts && n.status === 'queued' && n.queued_at != null && html`<div class="bar st-queued" title="Queued" style=${{ left: pct(n.queued_at - t0), width: pct(Math.max(1, tnow - n.queued_at)) }} />`}
          ${t.nudges && (n.nudges || []).map((x) => html`<i class="nudge" style=${{ left: pct(x - t0) }} title="watchdog intervention" />`)}
        </div>`)}
        ${s.snap?.status === 'running' && html`<i class="tl-now" style=${{ left: pct(tnow - t0) }}><b>${clock(tnow - t0)}</b></i>`}
      </div></div>
    </div>`;
}

// ── bottom: Logs ───────────────────────────────────────────────────────────
export function Logs({ s }) {
  const [q, setQ] = useState('');
  const ref = useRef();
  useEffect(() => { ref.current && (ref.current.scrollTop = ref.current.scrollHeight); }, [s.logs.length]);
  const t0 = s.snap?.created_at || 0;
  return html`<${Head} title="Logs"><input class="inp sm" placeholder="filter…" value=${q} onInput=${(e) => setQ(e.target.value)} /><//>
    <div class="logs" ref=${ref}>${s.logs.filter((l) => l[2].includes(q)).map(([t, k, text]) => html`<div class=${'lg lg-' + k}><span>${clock(Math.max(0, t - t0))}</span>${text}</div>`)}
      ${!s.logs.length && html`<div class="empty">status changes of this session appear here</div>`}</div>`;
}

function Elapsed({ n }) {
  const now = useNow(liveNode(n.status) && S.snap?.status === 'running');
  return dur(runSecs(n, now ? Math.floor(now / 1000) : undefined));
}

// ── right: Node (inspector + chat with the node's agent) ───────────────────
// The transcript itself (turn blocks, report and failure cards, the pinned
// question) lives in node-transcript.js.
function ModelPicker({ harness, model, onPick, member = false }) {
  const s = S, h = s.harnesses.find((x) => x.id === harness);
  useEffect(() => { if (h?.supports_model) loadModels(harness); }, [harness]);
  const models = s.models[harness]?.models || [];
  return html`<div class="row-in">
    <select class="inp" aria-label="Harness" value=${harness || ''} onChange=${(e) => onPick(e.target.value, null)}>
      ${!harness && html`<option value="" disabled selected>Choose a harness</option>`}
      ${s.harnesses.filter((x) => member || x.is_agent || x.id === harness).map((x) => html`<option value=${x.id} selected=${x.id === harness}>${x.id}</option>`)}</select>
    ${h?.supports_model && html`<input class="inp" aria-label="Model" list=${'models-' + harness} value=${model || ''} placeholder="default model" onInput=${(e) => onPick(harness, e.target.value || null)} />
      <datalist id=${'models-' + harness}>${models.map((m) => html`<option value=${m} />`)}</datalist>`}</div>`;
}
export function canRerunNode(n) {
  return ['done', 'failed', 'stale', 'skipped', 'stopped'].includes(n.status);
}

// Read the assignment first. Keep the editor mounted across tab changes so
// checking the transcript doesn't discard a work-in-progress revision.
function PhoneBrief({ n, t, edit, setEdit, up, modes, selectedMode, activeMode, flowMode, pickHarness, canRerun, keep, phone = false }) {
  const [editing, setEditing] = useState(false);
  const [sheet, setSheet] = useState(null);
  const [busy, setBusy] = useState(false);
  const scroll = useRef();
  const member = n.member;
  const writing = member ? n.draft || ['pending','done','stopped','failed'].includes(n.status) : editing || n.draft;
  const nameError = member && (!validMemberId(t.id) || ((n.adding || t.id !== n.id) && S.flow.tasks.some(task => task.id === t.id)));
  const [skills, setSkills] = useState(() => (t.skills || []).join(', '));
  const pending = n.status === 'pending';
  const skipped = n.status === 'skipped';
  const atomicUpdate = pending || skipped;
  const canChange = atomicUpdate || canRerun;
  const allNodes = nodes();
  const effectiveDeps = Array.isArray(t.depends_on) ? t.depends_on : (n.depends_on || []);
  const spaces = { flow: 'In place', task: 'Scratch', worktree: 'Require Git worktree' };
  const dirChanged = ['workspace', 'cwd'].some(k => (t[k] || '') !== (n.task[k] || ''));
  const dirty = !!edit && Object.keys(edit).some(k => JSON.stringify(t[k]) !== JSON.stringify(n.task[k]));
  const missingHarness = (!!t.husky || !!member) && !t.harness;
  const changeMode = (next) => {
    setSheet(null);
    setEditing(next);
    keep(next);
    if (!next) setEdit(null);
    if (scroll.current) scroll.current.scrollTop = 0;
  };
  const apply = async (mode) => {
    if (busy || missingHarness || (mode === 'continue' && dirChanged)) return;
    setBusy(true);
    try {
      if (member) {
        if (await saveMember(t, n.adding ? null : n.id)) {
          setEdit(null);
          if (!n.adding && n.draft) showCrewChat();
        }
      } else if (n.draft) await runDrafts(n.id);
      else if (atomicUpdate || canRerun) {
        const ok = atomicUpdate ? await updatePendingNode(n.id, t) : await rerun(n.id, t, mode);
        if (ok) changeMode(false);
      }
    } finally { setBusy(false); setSheet(null); }
  };
  const modeName = selectedMode ? activeMode?.label || selectedMode : 'Flow default (' + (flowMode || 'bypass') + ')';
  const settings = [
    ['Harness', t.harness || 'Unassigned'], ['Model', t.model || 'Default model'],
    ...(t.husky ? [['Husky', t.husky]] : []),
    ...(modes.length || t.permission_mode ? [['Agent mode', modeName]] : []),
    ['Directory', t.cwd || 'Project default'], ['Workspace', spaces[t.workspace] || 'Automatic'],
    ...(t.view === 'derby' ? [['Objective check', t.check || 'None']] : []),
    ...(member ? [] : [['Optional', t.optional ? 'Yes' : 'No']])
  ];
  return html`<div class="zb">
    <div class="zb-scroll" ref=${scroll}>
      ${member && html`<section class="zb-fields crew-fields">
        <label>Name<input class="inp" autocapitalize="off" spellcheck="false" maxlength="40" disabled=${!n.draft}
          value=${t.id} onInput=${e => up({ id: e.target.value })} /></label>
        ${nameError && html`<small role="alert">Use a unique, non-reserved name with 1–40 lowercase letters, digits, _ or -. Start with a letter or digit.</small>`}
        <label>Role<textarea class="inp" disabled=${!writing} rows="2" maxlength="500" value=${t.role || ''} placeholder="Responsibilities and expertise" onInput=${e => up({ role: e.target.value })} /></label>
        <label class="zb-optional"><span>Read only<small>Shares the folder lock and skips diff capture. Set permissions separately.</small></span>
          <input type="checkbox" disabled=${!writing} checked=${!!t.read_only} onChange=${e => up({ read_only: e.target.checked })} /></label>
        ${modes.length > 0 && (t.permission_mode || flowMode) === 'plan' && html`<small>Plan mode also uses a read-only lock.</small>`}
        <label>Skills<input class="inp" disabled=${!writing} value=${skills} placeholder="Comma-separated skills"
          onInput=${e => { setSkills(e.target.value); up({ skills: e.target.value.split(',').map(v => v.trim()).filter(Boolean) }); }} /></label>
        ${!n.draft && html`<div class="crew-row">
          ${n.resumable === false ? html`<small>Stateless (rolling context)</small>` : html`<button class="btn" disabled=${busy || !writing || !n.has_session}
            onClick=${async () => { setBusy(true); if (await crewAction('members/' + encodeURIComponent(n.id) + '/reset-session')) toast('Next message starts a new session'); setBusy(false); }}>New session</button>`}
          <button class="btn stop" disabled=${busy || !writing} onClick=${() => { if (confirm('Remove @' + n.id + ' and cancel queued work?')) removeSelected(); }}>Remove</button></div>`}
        ${!writing && html`<small>Settings unlock when this member is idle.</small>`}
      </section>`}
      ${!member && !n.draft && n.status === 'failed' && html`<${FailedContinueBox} n=${n} phone=${phone} />`}
      ${!member && !n.draft && skipped && html`<${SkippedRepairBox} n=${n} allNodes=${allNodes} phone=${phone} />`}
      ${(n.draft || member || (writing && atomicUpdate)) && html`<section class="zb-task">
        <div class="zb-line"><h3><${Icon} n="task" s=${19} />Task</h3><small>${member ? 'Optional instructions' : atomicUpdate ? 'Saved atomically with inputs' : 'Required before run'}</small></div>
        <textarea class="inp" aria-label="Task" disabled=${!writing} rows=${member ? 3 : 5} value=${t.in || ''} placeholder="What should this agent do?" onInput=${e => up({ in: e.target.value })} />
      </section>`}
      ${(writing || t.out) && html`<section>
        <div class="zb-line"><h3><${Icon} n="target" cls="zb-target" s=${19} />Expected output</h3>${writing && html`<small>Optional</small>`}</div>
        ${writing ? html`<textarea class="inp" aria-label="Expected output" rows="3" value=${t.out || ''} placeholder="Format, files or acceptance criteria" onInput=${e => up({ out: e.target.value || undefined })} />`
          : html`<p>${t.out}</p>`}
      </section>`}
      ${!member && (!!effectiveDeps.length || writing) && html`<section class="zb-inputs">
        <div class="zb-line"><h3><${Icon} n="branch" s=${19} />Inputs</h3><small>${effectiveDeps.length}</small></div>
        ${effectiveDeps.map(id => html`<div class="zb-input" key=${id}>
          <${Icon} n="link" s=${17} /><span>${id}${(t.allow_missing || []).includes(id) ? ' (allow missing)' : ''}</span>
          ${writing && html`<button type="button" class="ib" aria-label=${'Disconnect ' + id} onClick=${() => {
            if (skipped) {
              const nextDeps = effectiveDeps.filter((d) => d !== id);
              const nextMissing = (t.allow_missing || []).filter((d) => d !== id);
              up({ depends_on: nextDeps, allow_missing: nextMissing.length ? nextMissing : undefined });
            } else {
              setSheet({ id });
            }
          }}><${Icon} n="x" s=${17} /></button>`}
        </div>`)}
        ${writing && html`<small>${skipped ? 'Removing an input narrows depends_on in order and applies atomically with Brief edits.' : effectiveDeps.length ? 'Each result is appended to the task under its node ID.' : 'Connect a node on the canvas to add its output.'}</small>`}
      </section>`}
      <details class="zb-settings" key=${writing ? 'edit' : 'view'} open>
        <summary><${Icon} n="sliders" s=${19} /><span>Run settings</span><${Icon} n="chevD" s=${18} /></summary>
        ${!writing ? html`<dl>${settings.map(([label, value]) => html`<div><dt>${label}</dt><dd>${value}</dd></div>`)}</dl>`
        : html`<div class="zb-fields">
          ${t.husky && html`<div class="zb-line"><span>Husky · ${t.husky}</span><button class="btn" onClick=${() => up({ husky: null })}>Detach</button></div>`}
          ${missingHarness && html`<small role="alert">${member ? 'Choose a harness.' : 'Choose a harness for this husky.'}</small>`}
          <strong>Harness and model</strong>
          <${ModelPicker} member=${member} harness=${t.harness} model=${t.model} onPick=${pickHarness} />
          ${modes.length > 0 && html`<label>Agent mode
            <select class="inp" value=${selectedMode} onChange=${e => up({ permission_mode: e.target.value || undefined })}>
              <option value="">Flow default (${flowMode || 'bypass'})</option>
              ${modes.map(m => html`<option value=${m.id}>${m.label}</option>`)}
            </select></label>
            ${!!activeMode?.args?.length && html`<code>${activeMode.args.join(' ')}</code>`}`}
          <label>Working directory<input class="inp" autocapitalize="off" spellcheck="false" placeholder="Project default" value=${t.cwd || ''} onInput=${e => up({ cwd: e.target.value || undefined })} /></label>
          <label>Workspace<select class="inp" value=${t.workspace || ''} onChange=${e => up({ workspace: e.target.value || undefined })}>
            <option value="">Automatic</option>
            ${Object.entries(spaces).map(([id,label]) => html`<option value=${id}>${label}</option>`)}
          </select></label>
          ${t.view === 'derby' && html`<label>Objective check<input class="inp" value=${t.check || ''} maxlength="2000" placeholder="cargo test" onInput=${e => up({ check: e.target.value || undefined })} /></label>`}
          ${!member && html`<label class="zb-optional"><span>Optional node<small>Failure won’t fail the run.</small></span>
            <input type="checkbox" checked=${!!t.optional} onChange=${() => up({ optional: !t.optional })} /></label>`}
        </div>`}
      </details>
    </div>
    ${member && writing && html`<div class="zb-tools"><button class="zb-primary"
      disabled=${busy || missingHarness || nameError || (!dirty && !n.adding && !n.draft)} onClick=${() => apply()}>
      ${busy ? 'Saving…' : n.adding ? 'Add member' : 'Save changes'}</button></div>`}
    ${!member && (writing || canChange) && html`<div class="zb-tools">
      ${!writing ? html`<button onClick=${() => changeMode(true)}><${Icon} n="compose" s=${18} /> Edit settings</button>`
        : html`${!n.draft && html`<button class="zb-discard" disabled=${busy} onClick=${() => changeMode(false)}>${dirty ? 'Discard' : 'Cancel'}</button>`}
          <button class="zb-primary" disabled=${busy || missingHarness || (!n.draft && (!canChange || !dirty))}
            onClick=${() => n.draft || atomicUpdate ? apply('restart') : setSheet('rerun')}>
            ${busy ? 'Applying…' : n.draft ? 'Run this node' : skipped ? 'Apply & resume' : pending ? 'Apply before start' : 'Run options'}
          </button>`}
    </div>`}
    ${sheet && html`<${PhoneDrawer} title=${sheet.id ? 'Disconnect input?' : 'Run with changes'} close=${() => setSheet(null)}>
      ${sheet.id ? html`<p>Disconnect ${sheet.id} from ${n.id} immediately? Discarding edits won’t restore this link.</p>
        <button class="btn danger" onClick=${() => { disconnect(sheet.id, n.id); setSheet(null); }}>Disconnect</button>` :
        html`<button class="zb-choice" disabled=${busy || !canRerun} onClick=${() => apply('restart')}>
          <${Icon} n="refresh" s=${20} /><span>Rerun with changes<small>Restart from scratch with these settings.</small></span></button>
        <button class="zb-choice" disabled=${busy || dirChanged || !canRerun} onClick=${() => apply('continue')}>
          <${Icon} n="branch" s=${20} /><span>Continue with changes<small>${dirChanged ? 'A new working directory or workspace requires a restart.' : 'Keep the current workspace and hand off the revised settings.'}</small></span></button>`}
    <//>`}
  </div>`;
}

function Brief({ n, phone = false, keep }) {
  const [edit, setEdit] = useState(null);
  const local = n.draft && !n.member;
  const t = local ? n.task : { ...n.task, ...(edit || {}) };
  const up = (patch) => (local ? updateDraft(n.id, patch) : setEdit({ ...(edit || {}), ...patch }));
  const hInfo = S.harnesses.find((x) => x.id === t.harness);
  const modes = hInfo?.permission_modes || [];
  const flowMode = S.flow?.permission_mode || null;
  const effectiveMode = t.permission_mode || flowMode || 'bypass';
  const activeMode = modes.find((m) => m.id === effectiveMode)
    || (effectiveMode !== 'bypass' && (modes.find((m) => m.id === 'default') || [...modes].reverse().find((m) => m.id !== 'bypass')))
    || modes[0];
  const selectedMode = t.permission_mode
    ? (modes.some((m) => m.id === t.permission_mode) ? t.permission_mode : activeMode?.id || '')
    : '';
  const canRerun = canRerunNode(n);
  const pickHarness = (h, m) => {
    const patch = { harness: h, model: m };
    if (h !== t.harness && t.permission_mode) {
      const nextModes = S.harnesses.find((x) => x.id === h)?.permission_modes || [];
      if (!nextModes.some((x) => x.id === t.permission_mode)) patch.permission_mode = undefined;
    }
    up(patch);
  };
  return html`<${PhoneBrief} n=${n} t=${t} edit=${edit} setEdit=${setEdit} up=${up}
    modes=${modes} selectedMode=${selectedMode} activeMode=${activeMode} flowMode=${flowMode}
    pickHarness=${pickHarness} canRerun=${canRerun} keep=${keep || (() => {})} phone=${phone} />`;
}
// `split`: a plain Rerun button next to a menu of other fleet models — the
// phone composer and the transcript's failure card. `up` opens that menu above.
export function RerunMenu({ n, up = true, current = true, label = 'Rerun', split = false }) {
  const [menu, setMenu] = useState(false);
  const alts = S.fleet.filter((f) => !(f.harness === n.harness && f.model === n.model)).slice(0, 8);
  if (split) return html`<button class="btn" onClick=${(e) => { e.stopPropagation(); rerun(n.id); }}><${Icon} n="refresh" s=${12} /> Rerun</button>
    <span class="menu-wrap"><button class="btn" aria-expanded=${menu} onClick=${(e) => { e.stopPropagation(); setMenu(!menu); }}>Rerun on another model</button>
    ${menu && html`<div class="menu-scrim" onClick=${(e) => { e.stopPropagation(); setMenu(false); }} /><div class=${'menu' + (up ? ' up' : '')}>
      ${alts.map((f) => html`<button onClick=${(e) => { e.stopPropagation(); retryOn(n.id, f.harness, f.model); setMenu(false); }}>restart on ${f.harness} · ${f.model}</button>`)}
      ${alts.map((f) => html`<button onClick=${(e) => { e.stopPropagation(); retryOn(n.id, f.harness, f.model, 'continue'); setMenu(false); }}>continue on ${f.harness} · ${f.model}</button>`)}
      ${!alts.length && html`<div class="dim pad">add models to your fleet to retry on them</div>`}</div>`}</span>`;
  return html`<span class="menu-wrap"><button class="btn" onClick=${(e) => { e.stopPropagation(); setMenu(!menu); }}><${Icon} n="refresh" s=${12} /> ${label} <${Icon} n="chevD" s=${11} /></button>
    ${menu && html`<div class=${'menu' + (up ? ' up' : '')} onMouseLeave=${() => setMenu(false)}>
      ${current && html`<button onClick=${(e) => { e.stopPropagation(); rerun(n.id); setMenu(false); }}>restart on ${n.model || n.harness}</button>`}
      ${alts.map((f) => html`<button onClick=${(e) => { e.stopPropagation(); retryOn(n.id, f.harness, f.model); setMenu(false); }}>restart on ${f.harness} · ${f.model}</button>`)}
      ${alts.map((f) => html`<button onClick=${(e) => { e.stopPropagation(); retryOn(n.id, f.harness, f.model, 'continue'); setMenu(false); }}>continue on ${f.harness} · ${f.model}</button>`)}
      ${!alts.length && html`<div class="dim pad">add models to your fleet to retry on them</div>`}</div>`}</span>`;
}
// Phone node overflow: Rerun and fleet restart/continue actions live in a
// bottom sheet instead of a permanent composer row. The sheet reuses the same
// store actions as RerunMenu, so desktop and phone behavior stay identical.
function NodeActionsSheet({ n, onClose, includeCurrent = true, returnFocus = null }) {
  const first = useRef(), root = useSheetFocus(first, onClose, returnFocus);
  const alts = S.fleet.filter((f) => !(f.harness === n.harness && f.model === n.model)).slice(0, 8);
  const rerunnable = canRerunNode(n);
  const act = (fn) => () => { onClose(); fn(); };
  return html`<div class="ph-sheet-scrim node-sheet-scrim" onClick=${onClose}>
    <div class="ph-sheet node-sheet" ref=${root} role="dialog" aria-modal="true" aria-label="Node actions" onClick=${(e) => e.stopPropagation()}>
      <div class="sheet-title">Node actions</div>
      ${!rerunnable && html`<div class="dim sheet-empty">Rerun actions unlock when ${n.id} settles; Stop remains available in the node header while it is live.</div>`}
      ${includeCurrent && html`<button type="button" class="btn" ref=${rerunnable ? first : null} disabled=${!rerunnable} onClick=${act(() => rerun(n.id))}><${Icon} n="refresh" s=${14} /> Rerun on ${n.model || n.harness || 'current model'}</button>`}
      ${alts.length > 0 && html`<div class="sheet-section">Restart from scratch</div>`}
      ${alts.map((f, i) => html`<button type="button" class="btn" key=${`r-${f.harness}-${f.model}`} ref=${!includeCurrent && i === 0 ? first : null} disabled=${!rerunnable} onClick=${act(() => retryOn(n.id, f.harness, f.model))}>restart on ${f.harness} · ${f.model}</button>`)}
      ${alts.length > 0 && html`<div class="sheet-section">Continue with handoff</div>`}
      ${alts.map((f) => html`<button type="button" class="btn" key=${`c-${f.harness}-${f.model}`} disabled=${!rerunnable} onClick=${act(() => retryOn(n.id, f.harness, f.model, 'continue'))}>continue on ${f.harness} · ${f.model}</button>`)}
      ${!alts.length && rerunnable && html`<div class="dim sheet-empty">Add models to your fleet to retry on them.</div>`}
      <button type="button" class="btn sheet-cancel" ref=${!rerunnable || (!includeCurrent && !alts.length) ? first : null} onClick=${onClose}>Cancel</button>
    </div>
  </div>`;
}


// Failure recovery keeps the transcript-local actions promised by the desktop
// failure card, but the fleet picker is a bottom sheet on phone instead of a
// clipped popover. `includeCurrent` is false because the adjacent button already
// reruns on the current model.
function PhoneFailureActions({ n }) {
  const [open, setOpen] = useState(false);
  const pickerRef = useRef();
  const close = () => { setOpen(false); };
  return html`<button type="button" class="btn" onClick=${(e) => { e.stopPropagation(); rerun(n.id); }}><${Icon} n="refresh" s=${12} /> Rerun</button>
    <button type="button" class="btn" ref=${pickerRef} aria-haspopup="dialog" aria-expanded=${open} onClick=${(e) => { e.stopPropagation(); setOpen(true); }}>Rerun on another model</button>
    ${open && html`<${NodeActionsSheet} n=${n} includeCurrent=${false} onClose=${close} returnFocus=${pickerRef} />`}`;
}

export function canSteerNode(n, question) {
  return !!question || (!!n.session && ['done', 'failed', 'stopped'].includes(n.status));
}
// Unsent composer text stays with the run/node/question it was typed on, so
// switching selection cannot carry a draft onto another node.
const nodeDrafts = new Map();
export const nodeDraftKey = (runId, id, qid) => `${runId || ''}:${id}:${qid ?? ''}`;
function Provenance({ n }) {
  const rows = [
    n.spawned_by && ['spawned by', n.spawned_by],
    n.reviews && ['reviews', n.reviews],
    n.continues && ['continues', n.continues],
  ].filter(Boolean);
  if (!rows.length) return null;
  return html`<div class="prov">${rows.map(([label, id]) => html`<button title=${`open ${id}`} onClick=${() => focusNode(id)}>${label}: ${id}</button>`)}
    ${n.iteration != null && html`<button disabled>iteration v${n.iteration}</button>`}</div>`;
}
export function verdictLabel(v) {
  return ({ approved: '✓ approved', changes_requested: '↻ changes requested', blocked: '⊘ blocked' })[v?.verdict] || v?.verdict || 'review';
}
export function findingText(f) {
  return typeof f === 'string' ? f :
    [f?.severity, f?.file || f?.path, f?.line, f?.message || f?.body || f?.title].filter((x) => x != null && x !== '').join(' · ') || JSON.stringify(f);
}
export function nodeMessagesFor(n, messages) {
  return (messages || []).filter((m) => m.to === n.id || m.from === n.id);
}
function ContextDisclosure({ className = '', label, meta = '', preview = '', children, defaultOpen = false, forceOpen = false, icon = 'message', title = null }) {
  const [open, setOpen] = useState(defaultOpen);
  const expanded = forceOpen || open;
  return html`<section class=${'context-card ' + className + (expanded ? ' expanded' : '')}>
    <button type="button" class="context-summary" title=${title} aria-expanded=${expanded} onClick=${() => setOpen(!expanded)}>
      <${Icon} n=${expanded ? 'chevD' : 'chevR'} s=${13} />
      <${Icon} n=${icon} s=${15} />
      <b class="context-label">${label}</b>
      ${meta && html`<span class="context-meta">${meta}</span>`}
      ${!expanded && preview && html`<span class="context-preview">${preview}</span>`}
    </button>
    ${expanded && html`<div class="context-detail">${children}</div>`}
  </section>`;
}
function verdictLong(v) {
  const findings = v?.findings || [];
  return (v?.summary || '').length > 180 || findings.length > 1 || findings.some((f) => findingText(f).length > 180);
}
function VerdictBox({ n, collapsible = false, forceOpen = false }) {
  const v = n.review_verdict;
  if (!v) return null;
  const cls = v.verdict === 'approved' ? 'approved' : v.verdict === 'blocked' ? 'blocked' : '';
  const detail = html`<div class="verdict-detail">
    <div><b>${verdictLabel(v)}</b> on <button class="chip btn-chip" onClick=${() => focusNode(v.target)}>${v.target}</button> · round ${v.round}</div>
    ${v.summary && html`<div class="dim">${v.summary}</div>`}
    ${v.findings?.length > 0 && html`<ul>${v.findings.map((f) => html`<li>${findingText(f)}</li>`)}</ul>`}
  </div>`;
  if (!collapsible) return html`<div class=${'verdict-box ' + cls}>${detail}</div>`;
  const preview = firstLine(v.summary || (v.findings || []).map(findingText).find(Boolean) || '');
  const heading = [verdictLabel(v), v.round && 'round ' + v.round, v.target && 'on ' + v.target].filter(Boolean).join(' · ');
  return html`<${ContextDisclosure} className=${'verdict-box ' + cls} icon=${v.verdict === 'approved' ? 'check' : 'warn'}
    label=${verdictLabel(v)} meta=${[v.round && 'round ' + v.round, v.target && 'on ' + v.target].filter(Boolean).join(' · ')} title=${heading}
    preview=${preview} defaultOpen=${!verdictLong(v)} forceOpen=${forceOpen}>${detail}<//>`;
}
function NodeMessages({ n, messages, collapsible = false, forceOpen = false }) {
  const list = nodeMessagesFor(n, messages);
  if (!list.length) return null;
  const detail = html`<ul>${list.map((m) => html`<li key=${m.id}>
    <b>${m.from} → ${m.to}</b> <span class="dim">${m.read_at != null ? 'read' : 'unread'}</span> — ${m.body}
  </li>`)}</ul>`;
  if (!collapsible) return html`<div class="verdict-box node-messages" aria-label="Messages">
    <div><b>Messages</b> <span class="dim">(${list.length})</span></div>${detail}</div>`;
  const first = list[0];
  return html`<${ContextDisclosure} className="node-messages" icon="message" label=${'Messages · ' + list.length}
    meta=${`${first.from} → ${first.to}`} preview=${firstLine(first.body || '')} forceOpen=${forceOpen}>${detail}<//>`;
}
function NodeContext({ n, messages }) {
  const mail = nodeMessagesFor(n, messages);
  if (!n.review_verdict && !mail.length) return null;
  return html`<div class="node-context">
    <${VerdictBox} n=${n} collapsible />
    ${!!mail.length && html`<${NodeMessages} n=${n} messages=${mail} collapsible />`}
  </div>`;
}
function PhoneContext({ n, messages }) {
  const [open, show] = useState(null);
  const mail = (messages || []).filter((m) => m.to === n.id || m.from === n.id);
  const unread = mail.filter((m) => m.to === n.id && m.read_at == null).length;
  const v = n.review_verdict;
  if (!v && !mail.length) return null;
  const label = { approved: 'Approved', changes_requested: 'Changes requested', blocked: 'Blocked' };
  return html`<div class="z-context">
    ${v && html`<button class=${'z-verdict ' + v.verdict} aria-haspopup="dialog" onClick=${() => show('Review')}>
      <${Icon} n=${v.verdict === 'approved' ? 'check' : 'warn'} s=${17} />
      <b>${label[v.verdict] || v.verdict}</b> · Round ${v.round}
      ${!!v.findings?.length && html`<span> · ${v.findings.length} findings</span>`}
      <${Icon} n="chevR" s=${16} />
    </button>`}
    ${!!mail.length && html`<button aria-haspopup="dialog" onClick=${() => show('Messages')}>
      <${Icon} n="message" s=${17} /> Messages · ${mail.length}
      ${!!unread && html`<span class="z-unread">${unread} unread</span>`}<${Icon} n="chevR" s=${16} />
    </button>`}
    ${open && html`<${PhoneDrawer} title=${open} close=${() => show(null)}>
      ${open === 'Review' ? html`<${VerdictBox} n=${n} />` : html`<${NodeMessages} n=${n} messages=${mail} />`}
    <//>`}
  </div>`;
}

// Build text exports only from data delivered for this node.
export function artifactDownloadName(name) {
  const flattened = String(name || '').replace(/\\+/g, '/').split('/')
    .filter((part) => part && part !== '.' && part !== '..').join('_');
  const safe = flattened.replace(/[^a-z0-9._-]/gi, '_').replace(/^\.+/, '');
  return safe || 'artifact.txt';
}
export function textBytes(text) {
  return new TextEncoder().encode(text || '').length;
}
export function verdictArtifactText(v) {
  const findings = (v?.findings || []).map(findingText);
  return ['## ' + (v?.verdict || 'review'), [v?.target, v?.round && 'Round ' + v.round].filter(Boolean).join(' · '), v?.summary, ...findings]
    .filter(Boolean).join('\n\n');
}
export function chatExportText(n) {
  const turns = (n.turns || []).filter((t) => (t.text || '').trim());
  if (!turns.length) return '';
  const messages = turns.map(t => '## ' + t.role + '\n\n' + (t.text || ''));
  if (n.task?.in && turns[0]?.text !== n.task.in) messages.unshift('## Task\n\n' + n.task.in);
  return messages.join('\n\n');
}
export function nodeArtifacts(n) {
  const items = [];
  const report = n.output || (n.status === 'done' && n.turns?.findLast(t => t.role === 'agent')?.text);
  if (typeof report === 'string' && report.trim()) items.push({ name: n.id + '-output.md', text: report, label: 'Agent output', icon: 'artifacts', kind: 'export' });
  if (n.review_verdict) {
    items.push({ name: 'review.md', label: 'Review', icon: 'shield', kind: 'export', text: verdictArtifactText(n.review_verdict) });
  }
  const conversation = chatExportText(n);
  if (conversation.trim()) items.push({ name:'conversation.md', label:'Chat export', icon:'message', text:conversation, kind:'export' });
  if (typeof n.stderr === 'string' && n.stderr.trim()) items.push({ name:'stderr.txt', label:'Diagnostics', icon:'logs', text:n.stderr, kind:'export' });
  return items;
}

export function artifactFileUrl(runId, nodeId, path) {
  return `/api/runs/${encodeURIComponent(runId)}/nodes/${encodeURIComponent(nodeId)}/artifact?path=${encodeURIComponent(path)}`;
}
function useRunArtifactFiles(runId, nodeId, enabled, signature) {
  const key = JSON.stringify([runId || '', nodeId || '']);
  const [tick, setTick] = useState(0);
  const [state, setState] = useState({ key, files: [], loading: false, error: null });
  useEffect(() => {
    if (!enabled || !runId || !nodeId) {
      setState({ key, files: [], loading: false, error: null });
      return undefined;
    }
    let stale = false;
    setState((prev) => ({ key, files: prev.key === key ? prev.files : [], loading: true, error: null }));
    api(`/api/runs/${encodeURIComponent(runId)}/nodes/${encodeURIComponent(nodeId)}/artifacts`)
      .then((r) => {
        if (stale) return;
        setState({
          key,
          loading: false,
          error: null,
          files: (r?.files || []).map((f) => ({
            ...f,
            source: 'server',
            icon: f.kind === 'stderr' ? 'logs' : f.kind === 'patch' ? 'compare' : 'artifacts',
            url: artifactFileUrl(runId, nodeId, f.path),
          })),
        });
      })
      .catch((e) => {
        if (!stale) setState((prev) => ({ key, files: prev.key === key ? prev.files : [], loading: false, error: e?.message || String(e) }));
      });
    return () => { stale = true; };
  }, [key, enabled, signature, tick]);
  return { ...state, retry: () => setTick((x) => x + 1) };
}
export { ARTIFACT_PREVIEW_LIMIT } from './node-transcript.js';
function artifactKey(f) {
  return `${f.source || 'export'}:${f.path || f.name}`;
}
function NodeArtifacts({ n, runId = null, desktop = false }) {
  const [selected, selectFile] = useState(null);
  const owner = `${runId || ''}:${n.id}`;
  const signature = [n.status, n.detail_version, n.output_len, n.stderr_len, n.attempts?.length ?? n.attempts_count ?? 0].join(':');
  const server = useRunArtifactFiles(runId, n.id, desktop && !!runId && !n.draft, signature);
  useEffect(() => selectFile(null), [runId, n.id]);
  const items = nodeArtifacts(n).map((f) => ({ ...f, source: 'export', bytes: textBytes(f.text) }));
  const files = [...items, ...server.files];
  const selectedKey = selected?.owner === owner ? selected.key : null;
  const file = files.find((x) => artifactKey(x) === selectedKey);
  const downloadText = (f) => {
    const href = URL.createObjectURL(new Blob([f.text], { type:'text/plain;charset=utf-8' }));
    const a = document.createElement('a');
    a.href = href; a.download = artifactDownloadName(f.name);
    document.body.appendChild(a); a.click(); a.remove();
    setTimeout(() => URL.revokeObjectURL(href), 1000);
  };
  const row = (f) => html`<button key=${artifactKey(f)} aria-haspopup="dialog" onClick=${() => selectFile({ owner, key: artifactKey(f) })}>
    <span class="za-doc"><${Icon} n=${f.icon} s=${21} /></span>
    <span><b>${f.name}</b><small>${f.label} · ${size(f.bytes ?? textBytes(f.text))}${f.source === 'server' ? ' · run file' : ''}</small></span>
    <${Icon} n="chevR" s=${17} />
  </button>`;
  return html`<div class="za-files">
    ${!!items.length && html`<div class="za-section">Text exports</div>`}
    ${items.map(row)}
    ${desktop && html`<div class="za-section">Run files</div>`}
    ${desktop && server.loading && !server.files.length && html`<div class="za-status"><i class="spin" /> Scanning run files…</div>`}
    ${desktop && server.error && html`<div class="za-error" role="alert"><span>Run files unavailable: ${server.error}</span><button class="btn" onClick=${server.retry}>Retry</button></div>`}
    ${server.files.map(row)}
    ${!files.length && !server.loading && html`<p class="empty">No artifacts yet — this node has no report, review, chat export, diagnostics, or run files.</p>`}
    ${file && html`<${PhoneDrawer} title=${file.name} close=${() => selectFile(null)}>
      ${file.source === 'server'
        ? html`<a class="za-download" href=${file.url} download=${artifactDownloadName(file.name)}><${Icon} n="download" s=${18} /> Download</a><${ServerArtifactPreview} key=${file.url} file=${file} />`
        : html`<button class="za-download" onClick=${() => downloadText(file)}><${Icon} n="download" s=${18} /> Download</button>
          ${file.name.endsWith('.md') && file.name !== 'conversation.md' ? html`<${Report} text=${file.text} title=${file.label} />` : html`<pre>${file.text}</pre>`}`}
    <//>`}
  </div>`;
}

function TaskEditor({ n, close }) {
  const [text, change] = useState(n.task.in || '');
  const [busy, setBusy] = useState(false);
  const pending = n.status === 'pending';
  const terminal = !pending && !n.draft;
  const unchanged = !text.trim() || text === n.task.in;
  const save = async (mode = 'restart') => {
    if (busy || !text.trim()) return;
    setBusy(true);
    try {
      const task = { ...n.task, in: text };
      if (n.draft) { updateDraft(n.id, { in: text }); close(); }
      else if (pending ? await updatePendingNode(n.id, task) : await rerun(n.id, task, mode)) close();
    } finally { setBusy(false); }
  };
  return html`<${PhoneDrawer} title="Edit task" close=${close}>
    <textarea aria-label="Task" class="inp za-task" rows="6" value=${text} onInput=${e => change(e.target.value)} />
    ${!terminal ? html`<button class="za-download" disabled=${busy || unchanged} onClick=${() => save()}>Save task</button>`
      : html`<div class="task-edit-actions">
        <button class="za-download" disabled=${busy || unchanged} onClick=${() => save('restart')}>Rerun with new task</button>
        <button class="btn" disabled=${busy || unchanged} onClick=${() => save('continue')}>Continue with new task</button>
        <small class="dim">Rerun starts from scratch. Continue keeps the current workspace and hands off the revised task.</small>
      </div>`}
  <//>`;
}

export function MemberDrawer({ task }) {
  return html`<${PhoneDrawer} title="Add member" close=${() => set({ crewMember: null })}>
    ${S.crewMemberError && html`<div class="husky-error" role="alert">${S.crewMemberError}</div>`}
    <div class="crew-editor"><${Brief} n=${{ id: task.id, member: true, adding: true, draft: true, task, depends_on: [] }} /></div>
  <//>`;
}

export function NodePanel(props) {
  return isCrew(props.s)
    ? html`<${CrewInspector} ...${props} key=${props.s.runId + ':' + props.s.sel[0]} Editor=${Brief} />`
    : html`<${PipelineNodePanel} ...${props} />`;
}

function PipelineNodePanel({ s, phone = false, onOpenAnalysis = openAnalysis, onOpenDerby = openDerby }) {
  const id = s.sel[0], n = nodes(s).find((x) => x.id === id);
  const request = phone ? null : s.nodeTabRequest;
  const initialTab = () => resolveNodeTab({ phone, runId: s.runId, node: n, request });
  const [editingTask, editTask] = useState(null);
  const [tab, setTab] = useState(initialTab);
  const [keptBrief, setKeptBrief] = useState(null);
  const briefKey = JSON.stringify([s.runId, id, n?.draft]);
  const reading = tab === 'Brief';
  const [msg, setMsg] = useState('');
  const [sending, setSending] = useState(false);
  const sendBusy = useRef(false);
  const [actionsOpen, setActionsOpen] = useState(false);
  const draftKey = useRef(null);
  const moreRef = useRef();
  // A new request can target the already selected node. Snapshot refreshes
  // must not reset a tab chosen manually or replace the draft.
  useEffect(() => {
    if (!n) return;
    setTab(resolveNodeTab({ phone, runId: s.runId, node: n, request }));
  }, [s.runId, id, !!n?.draft, request]);
  const bodyRef = useRef();
  // The transcript follows its end; the other tabs open at their top.
  const progress = n?.status === 'running' ? n.progress : null;
  const turnCount = n?.turns?.length ?? n?.turns_count ?? 0;
  const stderrLen = n?.stderr?.length ?? n?.stderr_len ?? 0;
  const detailsPending = !!n?.detail_version && !n?._detail_loaded;
  const detailsError = detailsPending && n?._detail_error;
  const retryDetails = () => retryNodeDetail(s.runId, id);
  const signature = [turnCount, n?.status, stderrLen, progress?.bytes, progress?.activity, n?.detail_version].join(':');
  const hasOpenFailover = n?.status === 'waiting' && !!openFailoverForNode(s.snap, n.id);
  const [away, tail] = useFollowTail(bodyRef, [id,
    hasOpenFailover && tab === 'Transcript' ? 'Start'
      : phone && tab === 'Transcript' && n?.status === 'done' && turnCount <= 1 ? 'Start' : tab, signature]);
  if (!n) return html`<${Head} title="Node"><button class="ib ph-x" onClick=${() => set({ right: null })}><${Icon} n="x" /></button><//><div class="empty big">Select a card on the canvas.</div>`;
  const closeActions = () => { setActionsOpen(false); };
  const allNodes = nodes(s);
  const ids = allNodes.map((x) => x.id), i = ids.indexOf(id);
  const st = STATUS[n.status] || STATUS.pending;
  const failover = n.status === 'waiting' ? openFailoverForNode(s.snap, n.id) : null;
  const q = !failover ? (n.questions || []).find((x) => !x.closed && x.answer == null) : null;
  const pendingBlockers = n.status === 'pending' ? pendingFailoverBlockers(n.id, allNodes, s.snap) : [];
  const key = nodeDraftKey(s.runId, id, q?.id);
  if (draftKey.current !== key) {
    draftKey.current = key;
    setMsg(nodeDrafts.get(key) || '');
  }
  const setDraft = (v) => { nodeDrafts.set(key, v); setMsg(v); };
  const send = async () => {
    const text = msg.trim();
    if (!text || sendBusy.current) return;
    sendBusy.current = true;
    setSending(true);
    try {
      if (await steer(id, text)) { nodeDrafts.delete(key); setMsg(''); }
    } finally {
      sendBusy.current = false;
      setSending(false);
    }
  };
  const answerOption = async (option) => {
    if (!q || sendBusy.current) return false;
    sendBusy.current = true;
    setSending(true);
    try {
      return await answer(id, option, q.id);
    } finally {
      sendBusy.current = false;
      setSending(false);
    }
  };
  const live = liveNode(n.status);
  const canSteer = canSteerNode(n, q);
  const compose = composerState(n, q, canSteer, phone);
  const canEditTask = keptBrief !== briefKey &&
    (n.draft || ['pending', 'done', 'failed', 'stale', 'skipped', 'stopped'].includes(n.status));
  const m = nodeMetrics(n), note = attemptNote(n, s.flow);
  return html`<div class=${'np st-' + n.status + (phone ? ' np-phone' : ' np-inspector')}>
    <div class="np-h">
      <div class="np-id"><b title=${n.id}>${n.id}</b>${n.harness && html`<span class="np-pair"><span class=${'hz hz-' + n.harness}>${n.harness}</span><span class="dim">${n.model || 'default model'}</span></span>`}</div>
      <span class=${'pill st-' + n.status + (failover ? ' pill-failover' : q ? ' pill-ask' : '')}><${Dot} st=${n.status} /> ${failover ? 'Waiting for failover' : q ? 'Waiting for answer' : st.label}</span>
      ${!n.draft && html`<button type="button" class="ib np-more" ref=${moreRef} aria-label="Node actions" title="Node actions" aria-haspopup="dialog" aria-expanded=${actionsOpen} onClick=${() => setActionsOpen(true)}>···</button>`}
      ${!phone && html`<span class="ph-a">
        <button class="ib" title="Previous node" onClick=${() => select(ids[(i - 1 + ids.length) % ids.length])}><${Icon} n="chevL" /></button>
        <button class="ib" title="Next node" onClick=${() => select(ids[(i + 1) % ids.length])}><${Icon} n="chevR" /></button>
        <button class="ib ph-x" title="Close" onClick=${() => set({ right: null })}><${Icon} n="x" /></button></span>`}
    </div>
    <div class="np-m">
      <span title="Time spent across attempts"><${Icon} n="clock" s=${13} /> <${Elapsed} n=${n} /></span>
      <span title="Transcript turns"><${Icon} n="logs" s=${13} /> ${m.turns} ${m.turns === 1 ? 'turn' : 'turns'}</span>
      <span title=${live ? 'Output size · streamed so far' : 'Output size'}><${Icon} n="artifacts" s=${13} /> ${phone && n.output ? size(new Blob([n.output]).size) : m.size}</span>
      ${note && html`<span title=${note.title}>${note.text}</span>`}
      ${live && html`<button type="button" class="btn stop np-stop-inline" title="Stop this node — kills its agent, keeps the session" onClick=${() => stopRun(id)}><${Icon} n="stop" s=${12} /> Stop</button>`}</div>
    <div class="tabs">${['Transcript', 'Brief', 'Artifacts'].map((t) => html`<button aria-pressed=${tab === t} class=${tab === t ? 'on' : ''} onClick=${() => setTab(t)}>${({Transcript:'Chat',Brief:'Settings',Artifacts:'Artifacts'})[t]}${t === 'Brief' && keptBrief === briefKey && !reading && html`<span class="zb-dot" aria-label="Editing"> •</span>`}</button>`)}</div>
    ${tab === 'Transcript' && n.task?.view === 'compare' && html`<div class="analysis-entry"><button class="btn" disabled=${n.draft} onClick=${() => onOpenAnalysis(id)}><${Icon} n="compare" /> Open analysis</button></div>`}
    ${tab === 'Transcript' && n.task?.view === 'derby' && html`<div class="analysis-entry"><button class="btn" disabled=${n.draft} onClick=${() => onOpenDerby(id)}><${Icon} n="derby" /> Open derby</button></div>`}
    ${(reading || keptBrief === briefKey) && html`<div class="zb-panel" hidden=${!reading}>
      <${Brief} key=${briefKey} n=${n} phone=${phone} keep=${v => setKeptBrief(v ? briefKey : null)} />
    </div>`}
    <div class="np-scroll" hidden=${reading}>
      <div class=${'np-body' + (tab === 'Transcript' ? ' np-log' : '')} ref=${bodyRef} onScroll=${tail.onScroll}>
        ${tab === 'Transcript' && failover && html`<div class="fo-node-wrap"><${FailoverDecisionCard} action=${failover} node=${n} runId=${s.runId} surface="node" phone=${phone} /></div>`}
        ${tab === 'Transcript' && pendingBlockers.length > 0 && html`<div class="fo-pending-banner" role="status"><${Icon} n="branch" s=${13} /> ${formatPendingFailoverLabel(pendingBlockers, false)}</div>`}
        ${tab === 'Transcript' && html`<${Provenance} n=${n} />
          ${phone ? html`<${PhoneContext} key=${s.runId + ':' + id} n=${n} messages=${n.messages || s.snap?.messages} />`
            : html`<${NodeContext} key=${s.runId + ':' + id} n=${n} messages=${n.messages || s.snap?.messages} />`}`}
        ${tab === 'Transcript' && (detailsPending
          ? detailsError
            ? html`<${DetailLoadError} label="transcript detail" error=${detailsError} onRetry=${retryDetails} />`
            : html`<${TranscriptSkeleton} label="Syncing transcript stream…" />`
          : html`<${Transcript} n=${n} compact=${phone} onEditTask=${canEditTask ? () => editTask(briefKey) : null} failActions=${phone ? html`<${PhoneFailureActions} n=${n} />` : html`<${RerunMenu} n=${n} split />`} />`)}
        ${tab === 'Artifacts' && (detailsPending
          ? detailsError
            ? html`<${DetailLoadError} label="output detail" error=${detailsError} onRetry=${retryDetails} />`
            : html`<${TranscriptSkeleton} label="Syncing output…" />`
          : html`<${NodeArtifacts} key=${briefKey} n=${n} runId=${s.runId} desktop=${!phone} />`)}
      </div>
      ${away && html`<button class="np-jump" onClick=${tail.jump}>↓ new output</button>`}
    </div>
    ${q && html`<${AskCard} n=${n} q=${q} busy=${sending} onAnswer=${answerOption} />`}
    ${canEditTask && editingTask === briefKey && html`<${TaskEditor} key=${briefKey} n=${n} close=${() => editTask(null)} />`}
    ${tab !== 'Transcript' && !q ? null : failover ? null : n.draft ? html`<div class="steer np-steer"><div class="row-in np-bar"><button class="btn pri" onClick=${() => runDrafts(n.id)}><${Icon} n="play" s=${12} /> Run ${n.id}</button><span class="dim np-hint">or ▶ Run all new nodes in the top bar</span></div></div>`
      : html`<div class=${'steer np-steer ' + compose.mode + (phone ? ' steer-phone' : '')}>
        <div class="row-in np-compose">
          <textarea class="inp ta" rows="1" aria-label=${compose.aria} disabled=${!canSteer || sending} placeholder=${compose.placeholder}
            value=${msg} onInput=${(e) => setDraft(e.target.value)} onKeyDown=${(e) => {
              if (e.isComposing) return;
              if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); send(); }
            }} />
          <button type="button" class="btn pri send-round" title=${compose.label + ' (⌘↵)'} aria-label=${q ? 'Send answer' : 'Send and steer'} disabled=${!canSteer || !msg.trim() || sending} onClick=${send}><${Icon} n="arrowUp" s=${18} w=${2.2} /></button>
        </div>
      </div>`}
    ${actionsOpen && !n.draft && html`<${NodeActionsSheet} n=${n} onClose=${closeActions} returnFocus=${moreRef} />`}</div>`;
}

// ── right: Planner (chat with the supermodel) ──────────────────────────────
function plannerReply(text, legacyRaw) {
  const lines = text.split(/\r?\n/);
  const visible = [];
  let fence = null, hasFlow = false, matches = false, incomplete = false;
  for (const [i, line] of lines.entries()) {
    const marker = line.trim().match(/^(`{3,}|~{3,})(.*)$/);
    if (fence) {
      if (!fence.proposal) visible.push(line);
      if (marker && !marker[2] && marker[1][0] === fence.marker[0] && marker[1].length >= fence.marker.length) {
        if (fence.proposal) {
          hasFlow = true;
          matches = legacyRaw !== undefined && lines.slice(fence.start, i).join('\n').trim() === legacyRaw;
          incomplete = false;
        }
        fence = null;
      }
    } else if (marker) {
      const proposal = marker[2].trim().split(/\s+/, 1)[0].toLowerCase() === 'zori-flow';
      fence = { marker: marker[1], proposal, start: i + 1 };
      if (proposal) incomplete = true;
      visible.push(proposal ? '' : line);
    } else {
      visible.push(line);
    }
  }
  return { text: visible.join('\n').trim(), hasFlow, matches, incomplete };
}

export function plannerTranscript(turns = [], proposal) {
  // Old snapshots lack the source index. Match their stored YAML to the
  // transcript, leaving the card at the end if the source is unavailable.
  const legacyRaw = proposal?.turn == null ? proposal?.raw : undefined;
  const entries = turns.flatMap((t, i) => {
    if (t.role === 'system') return [];
    return [{ ...t, ...(t.role === 'agent' ? plannerReply(t.text, legacyRaw) : {}), i }];
  });
  const cardTurn = proposal?.turn ?? entries.findLast((e) => e.matches)?.i ?? -1;
  return { entries, cardTurn };
}

// Compact SSE carries proposal metadata before lazy detail arrives. During
// that hash-sync gap the card must explain why Apply/Run/Repair are disabled
// rather than implying the old or malformed graph is actionable.
export function proposalDetailSyncing(p) {
  return !!p?.hash && p.status === 'proposed' && p.valid === true && !p.spec?.tasks && !p.preview && !(p.errors?.length > 0);
}

// One line for the attention surfaces; invalid drafts must not read as runnable.
export function proposalSummary(p) {
  if (proposalDetailSyncing(p)) return 'proposal spec is syncing';
  const n = (p.preview ?? p.spec?.tasks ?? []).length;
  const nodes = `${n} ${n === 1 ? 'node' : 'nodes'}`;
  return p.valid ? `proposes ${nodes}` : `proposed ${nodes} that failed validation`;
}

// Planner dialogue uses the exact rail-gutter turn primitive as the node
// transcript. Human prompts stay literal plain text (so an operator-typed
// zori-flow fence remains text); planner replies render markdown, fold like
// long agent turns, and carry the same copy/reference actions.
export function plannerTurnRow(turn, model = null) {
  const human = turn.role === 'human';
  const text = turn.text || '';
  return {
    k: turn.i,
    num: pad((turn.i ?? 0) + 1),
    ts: turn.ts,
    text,
    role: human ? 'human' : 'planner',
    kind: 'turn',
    tag: null,
    meta: !human && model ? model : null,
    md: !human,
    omitEmpty: !human && !text.trim() && !!(turn.hasFlow || turn.incomplete),
    fold: !human && text.length > FOLD_CHARS,
  };
}

function PlannerTurn({ turn, model, compact = false }) {
  return html`<${TurnBlock} row=${plannerTurnRow(turn, model)} n=${{ id: 'chat', harness: 'planner' }} compact=${compact} />`;
}

// Move focus in document order after a menu closes. The browser cannot do
// this itself once the focused listbox is unmounted inside the same keydown.
function focusAfterControl(anchor, direction) {
  if (!anchor) return;
  const items = [...document.querySelectorAll('button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])')]
    .filter((el) => el.tabIndex >= 0 && !el.closest('[inert]') && el.getClientRects().length > 0);
  const at = items.indexOf(anchor);
  const target = at >= 0 ? items[at + direction] : null;
  (target || anchor).focus({ preventScroll: true });
}

// Desktop custom dark dropdown for selecting the planner model (phone keeps
// the native <select id="planner-model">).
function PlannerModelSelect({ picks, pick, disabled, onPick }) {
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const [below, setBelow] = useState(false);
  const wrapRef = useRef();
  const triggerRef = useRef();
  const listRef = useRef();
  const typeaheadRef = useRef({ text: '', at: 0 });
  const selectedIdx = pick ? picks.indexOf(pick) : -1;

  useEffect(() => {
    if (disabled && open) setOpen(false);
  }, [disabled, open]);

  useEffect(() => {
    if (!open) return;
    listRef.current?.focus({ preventScroll: true });
    const onPointerDown = (e) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target)) setOpen(false);
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    return () => document.removeEventListener('pointerdown', onPointerDown, true);
  }, [open]);

  useEffect(() => {
    if (!open) return;
    listRef.current?.children[active]?.scrollIntoView({ block: 'nearest' });
  }, [open, active, picks.length]);

  const openMenu = () => {
    if (disabled || !picks.length) return;
    const rect = triggerRef.current?.getBoundingClientRect();
    if (rect && typeof innerHeight === 'number') {
      setBelow(rect.top < 220 && (innerHeight - rect.bottom) > rect.top);
    } else {
      setBelow(false);
    }
    setActive(selectedIdx >= 0 ? selectedIdx : 0);
    setOpen(true);
  };
  const closeMenu = (restoreFocus = false) => {
    setOpen(false);
    if (restoreFocus) triggerRef.current?.focus({ preventScroll: true });
  };
  const choose = (item) => {
    if (!item) return;
    onPick(item);
    closeMenu(true);
  };
  const onTriggerKeyDown = (e) => {
    if (disabled || !picks.length) return;
    if (open) {
      onListKeyDown(e);
      return;
    }
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      openMenu();
    }
  };
  const typeaheadIndex = (key) => {
    const now = Date.now();
    const prev = typeaheadRef.current;
    const text = (now - prev.at < 700 ? prev.text : '') + key.toLowerCase();
    typeaheadRef.current = { text, at: now };
    const labels = picks.map((f) => `${f.harness} · ${f.model}`.toLowerCase());
    const start = text.length === 1 ? 1 : 0;
    for (let offset = start; offset < picks.length + start; offset++) {
      const idx = (active + offset) % picks.length;
      if (labels[idx].startsWith(text)) return idx;
    }
    return -1;
  };
  const onListKeyDown = (e) => {
    if (!picks.length) return;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setActive((i) => (i + 1) % picks.length);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setActive((i) => (i - 1 + picks.length) % picks.length);
    } else if (e.key === 'Home') {
      e.preventDefault();
      setActive(0);
    } else if (e.key === 'End') {
      e.preventDefault();
      setActive(picks.length - 1);
    } else if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      e.stopPropagation();
      choose(picks[active]);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      closeMenu(true);
    } else if (e.key === 'Tab') {
      e.preventDefault();
      closeMenu(false);
      focusAfterControl(triggerRef.current, e.shiftKey ? -1 : 1);
    } else if (e.key.length === 1 && !e.metaKey && !e.ctrlKey && !e.altKey) {
      const idx = typeaheadIndex(e.key);
      if (idx >= 0) {
        e.preventDefault();
        setActive(idx);
      }
    }
  };

  const label = pick ? `${pick.harness} · ${pick.model}` : 'No planner models';
  return html`<div class="z-model-dd" ref=${wrapRef}>
    <button type="button" id="planner-model" ref=${triggerRef}
      class=${'z-model-btn' + (open ? ' open' : '')}
      aria-label="Planner model"
      aria-haspopup="listbox"
      aria-expanded=${open}
      aria-controls=${open ? 'planner-model-listbox' : undefined}
      disabled=${disabled || !picks.length}
      title=${label}
      onClick=${() => (open ? closeMenu(false) : openMenu())}
      onKeyDown=${onTriggerKeyDown}>
      <span class="z-model-btn-text">${label}</span>
      <${Icon} n=${open ? 'chevU' : 'chevD'} s=${14} />
    </button>
    ${open && html`<div id="planner-model-listbox" ref=${listRef}
      class=${'z-model-menu' + (below ? ' below' : ' above')}
      role="listbox" aria-label="Planner models" tabIndex="-1"
      aria-activedescendant=${picks[active] ? `planner-model-opt-${active}` : undefined}
      onKeyDown=${onListKeyDown}>
      ${picks.map((f, i) => {
        const selected = i === selectedIdx;
        return html`<button type="button" key=${`${f.harness}\0${f.model}`}
          id=${`planner-model-opt-${i}`}
          role="option" tabIndex="-1"
          aria-selected=${selected}
          class=${'z-model-opt' + (selected ? ' selected' : '') + (i === active ? ' active' : '')}
          onMouseEnter=${() => setActive(i)}
          onClick=${() => choose(f)}>
          <span class=${'hz hz-' + f.harness}>${f.harness}</span>
          <span class="z-model-opt-name">${f.model}</span>
          <span class="z-model-opt-check" aria-hidden="true">${selected ? html`<${Icon} n="check" s=${13} />` : null}</span>
        </button>`;
      })}
    </div>`}
  </div>`;
}

// Inline harness & model picker for a single node inside a proposed DAG.
// Desktop renders a dark Zori popover; phone renders a bottom drawer with
// fleet quick-picks and native selects.
function ProposalAgentPicker({ s, phone, nodeId, harness, model, onSelect, onClose, returnFocus }) {
  const harnesses = useMemo(() => {
    const out = [];
    const seen = new Set();
    const push = (id, supportsModel) => {
      if (!id || seen.has(id)) return;
      seen.add(id);
      out.push({ id, supports_model: supportsModel });
    };
    for (const h of s.harnesses || []) {
      if (h.is_agent === false && h.id !== harness) continue;
      push(h.id, h.supports_model !== false);
    }
    for (const f of s.fleet || []) {
      if (f.harness) push(f.harness, true);
    }
    if (harness) push(harness, true);
    return out;
  }, [s.harnesses, s.fleet, harness]);

  const fleetPicks = useMemo(() => {
    const known = new Set((s.harnesses || []).map((h) => h.id));
    const hasRegistry = known.size > 0;
    const seen = new Set();
    const out = [];
    for (const f of s.fleet || []) {
      if (!f.harness) continue;
      if (hasRegistry && !known.has(f.harness)) continue;
      const hInfo = (s.harnesses || []).find((h) => h.id === f.harness);
      const m = hInfo?.supports_model === false ? null : (f.model || null);
      const key = `${f.harness}\0${m || ''}`;
      if (seen.has(key)) continue;
      seen.add(key);
      out.push({ harness: f.harness, model: m });
    }
    return out;
  }, [s.fleet, s.harnesses]);

  const [selHarness, setSelHarness] = useState(harness || harnesses[0]?.id || '');
  const popRef = useRef();
  const [popPos, setPopPos] = useState(null);

  useEffect(() => { setSelHarness(harness || harnesses[0]?.id || ''); }, [nodeId, harness]);

  const hInfo = harnesses.find((h) => h.id === selHarness);
  const regHarness = (s.harnesses || []).find((h) => h.id === selHarness);
  const supportsModel = hInfo ? hInfo.supports_model !== false : true;

  useEffect(() => {
    if (selHarness && regHarness?.supports_model) loadModels(selHarness);
  }, [selHarness, regHarness?.supports_model]);

  useLayoutEffect(() => {
    if (phone) return;
    let frame = 0;
    const measure = () => {
      frame = 0;
      const trigger = returnFocus?.current;
      const pop = popRef.current;
      if (!trigger || !pop || typeof innerWidth !== 'number' || typeof innerHeight !== 'number') return;
      const tr = trigger.getBoundingClientRect();
      const rowRect = (trigger.closest('.prop-n') || trigger).getBoundingClientRect();
      const scrollHost = trigger.closest('.np-body') || trigger.closest('.planner-log');
      const hostRect = scrollHost?.getBoundingClientRect();
      const margin = 8;
      const gap = 5;
      const boundTop = Math.max(margin, (hostRect?.top ?? margin) + margin);
      const boundBottom = Math.min(innerHeight - margin, (hostRect?.bottom ?? innerHeight - margin) - margin);
      const width = Math.min(Math.max(rowRect.width, 280), innerWidth - margin * 2);
      const left = Math.min(Math.max(margin, rowRect.left), Math.max(margin, innerWidth - width - margin));
      const natural = Math.max(48, Math.min(pop.scrollHeight || 240, 310));
      const belowSpace = Math.max(0, boundBottom - tr.bottom - gap);
      const aboveSpace = Math.max(0, tr.top - boundTop - gap);
      const below = belowSpace >= Math.min(natural, 220) || belowSpace >= aboveSpace;
      const available = Math.max(0, Math.floor(below ? belowSpace : aboveSpace));
      const maxHeight = Math.max(1, Math.min(310, natural, available));
      const shown = Math.min(natural, maxHeight);
      const unclampedTop = below ? tr.bottom + gap : tr.top - gap - shown;
      const top = Math.max(boundTop, Math.min(unclampedTop, boundBottom - shown));
      const next = {
        left: Math.round(left), top: Math.round(top), width: Math.round(width),
        maxHeight: Math.floor(maxHeight), above: !below,
      };
      setPopPos((prev) => (
        prev && prev.left === next.left && prev.top === next.top && prev.width === next.width
          && prev.maxHeight === next.maxHeight && prev.above === next.above ? prev : next
      ));
    };
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(measure);
    };
    measure();
    document.addEventListener('scroll', schedule, true);
    addEventListener('resize', schedule);
    let observer = null;
    if (typeof ResizeObserver === 'function' && popRef.current) {
      observer = new ResizeObserver(schedule);
      observer.observe(popRef.current);
    }
    return () => {
      if (frame) cancelAnimationFrame(frame);
      document.removeEventListener('scroll', schedule, true);
      removeEventListener('resize', schedule);
      observer?.disconnect();
    };
  }, [phone, returnFocus]);

  useEffect(() => {
    if (phone) return;
    const onPointerDown = (e) => {
      if (popRef.current && !popRef.current.contains(e.target) && !returnFocus?.current?.contains?.(e.target)) {
        onClose();
      }
    };
    const onKeyDown = (e) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
        returnFocus?.current?.focus?.({ preventScroll: true });
      }
    };
    document.addEventListener('pointerdown', onPointerDown, true);
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true);
      document.removeEventListener('keydown', onKeyDown, true);
    };
  }, [phone, onClose, returnFocus]);

  const modelState = s.models?.[selHarness];
  const models = useMemo(() => {
    const out = [];
    const seen = new Set();
    const push = (m) => { if (m && !seen.has(m)) { seen.add(m); out.push(m); } };
    if (selHarness === harness && model) push(model);
    if (modelState?.default) push(modelState.default);
    for (const f of fleetPicks) if (f.harness === selHarness && f.model) push(f.model);
    for (const m of modelState?.models || []) push(m);
    return out;
  }, [selHarness, harness, model, modelState, fleetPicks]);

  const pickHarness = (nextHarness) => {
    if (!nextHarness) return;
    setSelHarness(nextHarness);
    const nextInfo = harnesses.find((h) => h.id === nextHarness);
    const nextSupports = nextInfo ? nextInfo.supports_model !== false : true;
    const nextReg = (s.harnesses || []).find((h) => h.id === nextHarness);
    if (nextReg?.supports_model) loadModels(nextHarness);
    if (!nextSupports) {
      onSelect(nextHarness, null);
      return;
    }
    const nextModel = nextHarness === harness
      ? (model || null)
      : (s.models?.[nextHarness]?.default || fleetPicks.find((f) => f.harness === nextHarness)?.model || null);
    onSelect(nextHarness, nextModel);
  };

  const currentModel = selHarness === harness ? (model || '') : '';

  if (phone) {
    return html`<${PhoneDrawer} title=${`${nodeId} · Model`} close=${onClose}>
      <div class="prop-agent-sheet">
        ${fleetPicks.length > 0 && html`<div class="prop-agent-sec">
          <div class="prop-agent-sec-h">Fleet</div>
          <div class="prop-agent-fleet">${fleetPicks.map((f) => {
            const active = f.harness === harness && (f.model || null) === (model || null);
            return html`<button type="button" key=${`${f.harness}\0${f.model || ''}`}
              class=${'prop-agent-opt' + (active ? ' selected' : '')}
              aria-pressed=${active}
              onClick=${() => { onSelect(f.harness, f.model); onClose(); }}>
              <${Icon} n="star" s=${12} />
              <span class=${'hz hz-' + f.harness}>${f.harness}</span>
              <span class="prop-agent-opt-m">${f.model || 'default model'}</span>
              ${active && html`<${Icon} n="check" s=${14} />`}
            </button>`;
          })}</div>
        </div>`}
        <div class="prop-agent-sec">
          <div class="prop-agent-sec-h">Harness & model</div>
          <label class="prop-agent-field"><span>Harness</span>
            <select class="inp" aria-label="Node harness" value=${selHarness} onChange=${(e) => pickHarness(e.target.value)}>
              ${harnesses.map((h) => html`<option key=${h.id} value=${h.id}>${h.id}</option>`)}
            </select>
          </label>
          ${supportsModel ? html`<label class="prop-agent-field"><span>Model</span>
            <select class="inp" aria-label="Node model" value=${currentModel} onChange=${(e) => onSelect(selHarness, e.target.value || null)}>
              <option value="">Default model</option>
              ${models.map((m) => html`<option key=${m} value=${m}>${m}</option>`)}
            </select>
          </label>` : html`<div class="prop-agent-note">This harness uses its default model (per-run model not supported).</div>`}
          ${supportsModel && modelState?.loading && html`<div class="prop-agent-note">Loading models…</div>`}
          ${supportsModel && modelState?.error && html`<div class="prop-agent-note err">${modelState.error}</div>`}
        </div>
        <button type="button" class="btn pri prop-agent-done" onClick=${onClose}>Done</button>
      </div>
    <//>`;
  }

  return html`<div ref=${popRef}
    class=${'prop-agent-pop' + (popPos?.above ? ' above' : ' below')}
    style=${popPos ? {
      left: `${popPos.left}px`, top: `${popPos.top}px`, width: `${popPos.width}px`, maxHeight: `${popPos.maxHeight}px`,
    } : { visibility: 'hidden' }}
    role="dialog" aria-label=${`Choose harness and model for ${nodeId}`}>
    <div class="prop-agent-pop-h">
      <strong class="cut">${nodeId}</strong>
      <button type="button" class="ib sm" aria-label="Close model picker" onClick=${() => { onClose(); returnFocus?.current?.focus?.({ preventScroll: true }); }}><${Icon} n="x" s=${12} /></button>
    </div>
    ${fleetPicks.length > 0 && html`<div class="prop-agent-sec">
      <div class="prop-agent-sec-h">Fleet</div>
      <div class="prop-agent-fleet">${fleetPicks.map((f) => {
        const active = f.harness === harness && (f.model || null) === (model || null);
        return html`<button type="button" key=${`${f.harness}\0${f.model || ''}`}
          class=${'prop-agent-opt' + (active ? ' selected' : '')}
          aria-pressed=${active}
          onClick=${() => { onSelect(f.harness, f.model); onClose(); returnFocus?.current?.focus?.({ preventScroll: true }); }}>
          <${Icon} n="star" s=${11} />
          <span class=${'hz hz-' + f.harness}>${f.harness}</span>
          <span class="prop-agent-opt-m">${f.model || 'default model'}</span>
          <span class="prop-agent-opt-check" aria-hidden="true">${active ? html`<${Icon} n="check" s=${12} />` : null}</span>
        </button>`;
      })}</div>
    </div>`}
    <div class="prop-agent-sec">
      <div class="prop-agent-sec-h">Harness</div>
      <div class="prop-agent-harnesses" role="group" aria-label="Node harness">
        ${harnesses.map((h) => html`<button type="button" key=${h.id}
          class=${'prop-agent-pill' + (selHarness === h.id ? ' active' : '')}
          aria-pressed=${selHarness === h.id}
          onClick=${() => pickHarness(h.id)}>${h.id}</button>`)}
      </div>
    </div>
    <div class="prop-agent-sec">
      <div class="prop-agent-sec-h">Model${supportsModel && regHarness?.supports_model ? html`<button type="button" class="ib sm" title="Refresh models" aria-label="Refresh models" onClick=${() => loadModels(selHarness, true)}><${Icon} n="refresh" s=${11} /></button>` : null}</div>
      ${!supportsModel
        ? html`<div class="prop-agent-note">Default model only (per-run model not supported)</div>`
        : html`<div class="prop-agent-models" role="listbox" aria-label="Node models">
            ${modelState?.loading && html`<div class="prop-agent-note">Loading models…</div>`}
            ${modelState?.error && html`<div class="prop-agent-note err">${modelState.error}</div>`}
            <button type="button" role="option" aria-selected=${selHarness === harness && !model}
              class=${'prop-agent-opt' + (selHarness === harness && !model ? ' selected' : '')}
              onClick=${() => { onSelect(selHarness, null); onClose(); returnFocus?.current?.focus?.({ preventScroll: true }); }}>
              <span class="prop-agent-opt-m dim">Default model</span>
              <span class="prop-agent-opt-check" aria-hidden="true">${selHarness === harness && !model ? html`<${Icon} n="check" s=${12} />` : null}</span>
            </button>
            ${models.map((m) => {
              const active = selHarness === harness && model === m;
              return html`<button type="button" key=${m} role="option" aria-selected=${active}
                class=${'prop-agent-opt' + (active ? ' selected' : '')}
                onClick=${() => { onSelect(selHarness, m); onClose(); returnFocus?.current?.focus?.({ preventScroll: true }); }}>
                <span class="prop-agent-opt-m">${m}</span>
                <span class="prop-agent-opt-check" aria-hidden="true">${active ? html`<${Icon} n="check" s=${12} />` : null}</span>
              </button>`;
            })}
          </div>`}
    </div>
  </div>`;
}

function PlannerProposal({ s, phone, p, onPlace, onRun, onOpenRun, onRepair, canRepair, onReject = rejectProposal }) {
  const effective = effectiveProposal(p, s);
  const tasks = effective.preview ?? effective.spec?.tasks;
  const proposed = p.status === 'proposed';
  const syncing = proposalDetailSyncing(p);
  const canApply = !syncing && p.valid && !!effective.spec?.tasks;
  const placed = p.placed_at != null;
  const canEditNodes = proposed && canApply && !!p.hash && !placed;
  const overrides = (p.hash && s?.proposalEdits?.hash === p.hash) ? s.proposalEdits.nodes : null;
  const errors = p.errors?.length ? p.errors : ['The graph did not pass validation.'];
  const invalidLabel = p.errors?.length ? `Invalid · ${p.errors.length} error${p.errors.length === 1 ? '' : 's'}` : 'Invalid';
  const labels = { proposed: syncing ? 'Syncing spec…' : placed ? 'Placed' : p.valid ? 'Valid DAG' : invalidLabel, launched: p.run_id ? 'Launched' : 'Launching…', rejected: 'Rejected' };
  const pill = syncing ? 'st-running' : !p.valid ? 'st-failed' : proposed ? 'st-done' : 'st-pending';
  const [expanded, expand] = useState(false);
  const [editingNode, setEditingNode] = useState(null);
  const [pendingAction, setPendingAction] = useState(null);
  const actionBusy = useRef(false);
  const editBtnRef = useRef();
  useEffect(() => { setEditingNode(null); }, [p.hash]);
  const invoke = (name, fn) => {
    if (actionBusy.current) return;
    actionBusy.current = true;
    setPendingAction(name);
    Promise.resolve().then(fn).finally(() => { actionBusy.current = false; setPendingAction(null); });
  };
  const compact = phone && p.valid && p.status === 'launched' && p.run_id && tasks?.length && !p.warnings?.length;
  if (compact && !expanded) return html`<article class="prop z-run" aria-label="Launched flow">
    <button class="z-run-toggle" aria-expanded="false" onClick=${() => expand(true)}>
      <span class="z-graph"><${Icon} n="pipelines" s=${22} /></span>
      <span><b>${effective.spec?.name || 'Workflow'}</b><small>${tasks.length} ${tasks.length === 1 ? 'node' : 'nodes'} · Launched</small></span>
      <${Icon} n="chevD" s=${16} />
    </button>
    <button class="z-open" onClick=${() => onOpenRun(p.run_id)}>Open run</button>
  </article>`;
  return html`<article class=${'prop' + (p.valid ? '' : ' invalid') + (syncing ? ' syncing' : '')} aria-label="Flow proposal">
    ${!!compact && html`<button class="z-collapse" aria-expanded="true" onClick=${() => expand(false)}>Hide nodes <${Icon} n="chevU" /></button>`}
    <div class="prop-h row-in">
      <span class="row-in"><${Icon} n="planner" s=${13} /> <strong>Proposal</strong></span>
      ${tasks && html`<span class="dim">${tasks.length} ${tasks.length === 1 ? 'node' : 'nodes'}</span>`}
      <span class=${'pill ' + pill}>${labels[p.status] || p.status}</span>
    </div>
    ${syncing && html`<div class="prop-sync" role="status"><i class="spin" aria-hidden="true" /> Syncing the validated graph detail… actions unlock when it arrives.</div>`}
    ${tasks?.length > 0 && html`<ul class="prop-nodes" aria-label="Proposed nodes">
      ${tasks.map((t) => {
        const isEditing = canEditNodes && !!t.id && editingNode === t.id;
        const isEdited = !!(t.id && overrides?.[t.id]);
        const agentText = `${t.harness || 'No harness'}${t.model ? ' · ' + t.model : ''}`;
        return html`<li key=${t.id || agentText} class=${'prop-n' + (isEditing ? ' editing' : '')}>
          <b>${t.id || 'Unnamed node'}</b>
          ${canEditNodes && t.id ? html`<button type="button"
            ref=${isEditing ? editBtnRef : null}
            class=${'prop-agent-btn' + (isEdited ? ' edited' : '') + (isEditing ? ' open' : '')}
            aria-label=${`Change harness and model for ${t.id}`}
            aria-haspopup="dialog"
            aria-expanded=${isEditing}
            title=${`${agentText} — click to change harness or model`}
            onClick=${(e) => {
              e.stopPropagation();
              if (isEditing) setEditingNode(null);
              else { editBtnRef.current = e.currentTarget; setEditingNode(t.id); }
            }}>
            <span class="prop-agent-text">${agentText}</span>
            <${Icon} n=${isEditing ? 'chevU' : 'chevD'} s=${12} />
          </button>` : html`<span class="dim">${agentText}</span>`}
          <span class="dim prop-deps">${t.depends_on?.length ? '← ' + t.depends_on.join(', ') : 'root'}</span>
          ${isEditing && html`<${ProposalAgentPicker}
            s=${s} phone=${phone} nodeId=${t.id} harness=${t.harness || ''} model=${t.model || null}
            returnFocus=${editBtnRef}
            onSelect=${(nextH, nextM) => setProposalNodeOverride(p.hash, t.id, nextH, nextM)}
            onClose=${() => setEditingNode(null)} />`}
        </li>`;
      })}
    </ul>`}
    ${!p.valid && !syncing && html`<div class="prop-errors">
      <strong>Validation errors</strong>
      <ul>${errors.map((error) => html`<li>${error}</li>`)}</ul>
    </div>`}
    ${p.warnings?.length > 0 && html`<ul class="prop-warnings" aria-label="Proposal warnings">${p.warnings.map((warning) => html`<li>${warning}</li>`)}</ul>`}
    ${proposed && placed && html`<div class="dim prop-edit-note">Placed on canvas — harness and model editing is locked here; Run as new run uses this reviewed spec.</div>`}
    ${proposed && html`<div class="row-in prop-actions">
      <button class="btn pri" disabled=${!canApply || placed || !!pendingAction} onClick=${() => invoke('place', () => onPlace(effective))}>${placed ? 'Placed' : 'Place on canvas'}</button>
      <button class="btn" disabled=${!canApply || !!pendingAction} onClick=${() => invoke('run', () => onRun(effective))}>${pendingAction === 'run' ? 'Launching…' : 'Run as new run'}</button>
      ${!p.valid && html`<button class="btn stop" disabled=${!canRepair || syncing || !!pendingAction} onClick=${() => invoke('repair', () => onRepair(p))}>${pendingAction === 'repair' ? 'Asking…' : 'Ask planner to fix'}</button>`}
      <button class="btn danger" disabled=${!!pendingAction} onClick=${() => invoke('reject', () => onReject(p))}>${pendingAction === 'reject' ? 'Rejecting…' : 'Reject'}</button>
    </div>`}
    ${p.run_id && html`<div class="prop-actions"><button class="btn" onClick=${() => onOpenRun(p.run_id)}>Open run</button></div>`}
  </article>`;
}

const plannerProgress = {
  pending: 'Planner is queued…',
  queued: 'Planner is queued…',
  running: 'Planner is working…',
  supervising: 'Planner is checking its reply…',
};

function PlannerWelcome({ choose }) {
  return html`<div class="z-welcome">
    <div class="z-aurora" aria-hidden="true"></div>
    <h1>What’s the plan?</h1>
    <div class="z-prompts">
      ${[['pipelines', 'Plan a workflow', 'Plan a workflow for '],
         ['branch', 'Review changes', 'Review the latest changes in '],
         ['runs', 'Summarize the last run', 'Summarize the last run and flag anything that needs my attention.']]
        .map(([icon, name, prompt]) => html`<button onClick=${() => choose(prompt)}><${Icon} n=${icon} s=${19} />${name}</button>`)}
    </div>
  </div>`;
}

// The phone shell owns the composer while Fleet or a run covers the Planner.
export function usePlannerComposer() {
  const [drafts, setDrafts] = useState(() => new Map());
  const [sending, setSending] = useState(false);
  const sendBusy = useRef(false);
  return { drafts, setDrafts, sending, setSending, sendBusy };
}

export function Planner(props) {
  const ownComposer = usePlannerComposer();
  return html`<${PlannerPanel} ...${props} composer=${props.composer || ownComposer} />`;
}

export function PlannerPanel({ s, composer, phoneInfo, onPlaceProposal = applyProposal, onOpenRun = openRun }) {
  const { drafts, setDrafts, sending, setSending, sendBusy } = composer;
  const draftKey = s.chat || 'new-chat';
  const v = drafts.get(draftKey) || '';
  const setText = (text) => setDrafts(current => {
    const next = new Map(current);
    if (text) next.set(draftKey, text);
    else next.delete(draftKey);
    return next;
  });
  const [history, showHistory] = useState(false);
  const input = useRef();
  const chats = s.runs.filter((r) => r.kind === 'chat' || r.chat_title);
  const agents = s.harnesses.filter((h) => h.is_agent && h.supports_model && h.supports_resume);
  const picks = s.fleet.filter((f) => f.model && agents.some((a) => a.id === f.harness));
  const pick = picks.find((f) => f.harness === s.plannerPick?.harness && f.model === s.plannerPick?.model) || picks[0];
  const ref = useRef();
  const node = plannerNode(s);
  const p = node?.proposal, active = activePlannerProposal(s);
  const chatTitle = node?.turns?.find((t) => t.role === 'human')?.text.trim().replace(/\s+/g, ' ').slice(0, 48) || s.chat;
  const { entries, cardTurn } = useMemo(() => plannerTranscript(node?.turns, p), [node?.turns, p]);
  const progress = plannerProgress[node?.status];
  const detailsPending = !!node?.detail_version && !node?._detail_loaded;
  const detailsError = detailsPending && node?._detail_error;
  const retryDetails = () => retryNodeDetail(s.chat, 'chat');
  const busy = sending || !!progress || (!!s.chat && (!node || detailsPending));
  const phone = !!s.narrow;
  const canSend = !busy && (s.chat || pick) && !!v.trim();
  const canRepair = !busy && (node?.status === 'waiting' || (!!node?.session && ['done', 'stopped'].includes(node.status)));
  const turnCount = node?.turns?.length ?? node?.turns_count ?? 0;
  const signature = [turnCount, node?.status, node?.progress?.activity, node?.progress?.activity_events,
    p?.hash, p?.turn, p?.status, p?.run_id, detailsPending].join(':');
  const [away, tail] = useFollowTail(ref, [s.chat || 'new-chat', 'Transcript', signature]);

  const send = async () => {
    if (!canSend || sendBusy.current) return;
    sendBusy.current = true;
    setSending(true);
    try {
      if (await plannerSend(v.trim(), pick?.harness, pick?.model)) {
        const destination = S.chat || 'new-chat';
        setDrafts(current => {
          const next = new Map(current);
          const remaining = next.get(draftKey);
          next.delete(draftKey);
          // Text typed during a new-chat POST belongs to the conversation it opened.
          if (remaining && remaining !== v) next.set(destination, remaining);
          return next;
        });
      }
    } finally {
      sendBusy.current = false;
      setSending(false);
    }
  };
  const repair = async (proposal) => {
    if (!canRepair || sendBusy.current) return;
    sendBusy.current = true;
    setSending(true);
    try { await repairProposal(proposal); }
    finally { sendBusy.current = false; setSending(false); }
  };
  const changeChat = (id) => {
    showHistory(false);
    if (id === s.chat) return;
    openChat(id);
  };
  const card = p && html`<${PlannerProposal} key=${p.hash || p.run_id || p.turn} s=${s} phone=${phone} p=${p} onPlace=${onPlaceProposal} onRun=${(proposal) => runProposal(proposal, onOpenRun)}
    onOpenRun=${onOpenRun} onRepair=${repair} canRepair=${canRepair} />`;
  const historyRows = html`${phoneInfo}
    <button class="z-chat" onClick=${() => changeChat(null)}><${Icon} n="compose" s=${18} />New chat</button>
    ${s.chat && !chats.some((c) => c.run_id === s.chat) && html`<div class="z-chat current">${chatTitle}</div>`}
    ${chats.map((c) => html`<button key=${c.run_id} class=${'z-chat' + (s.chat === c.run_id ? ' current' : '')}
      onClick=${() => changeChat(c.run_id)}><${Icon} n="message" s=${18} /><span>${c.chat_title}</span></button>`)}`;
  return html`<div class=${'np planner-panel' + (phone ? ' planner-phone' : ' planner-desktop')}>
    <div class="planner-controls">
      <header class="z-toolbar">
        <button class="ib" aria-label="Chat history" aria-haspopup="dialog" disabled=${sending} onClick=${() => showHistory(true)}><${Icon} n="history" s=${23} /></button>
        <strong><button type="button" class="z-lead z-polaris" aria-label="About Zori" aria-haspopup="dialog" onClick=${showZymi}></button>Planner</strong>
        ${active && html`<span class="prop-live" title=${'Planner ' + proposalSummary(active) + ' — ' + proposalStatus(active)}><${Icon} n="planner" s=${12} /> proposal</span>`}
        <span class="grow" />
        <button class="ib planner-new" aria-label="New chat" disabled=${sending}
          onClick=${() => { changeChat(null); input.current?.focus(); }}><${Icon} n="compose" s=${22} /></button>
        ${!phone && html`<button class="ib ph-x" aria-label="Close planner" onClick=${() => set({ right: null })}><${Icon} n="x" /></button>`}
      </header>
      ${history && html`<${PhoneDrawer} title="Chats" close=${() => showHistory(false)}>${historyRows}<//>`}
    </div>
    <div class="np-scroll planner-scroll">
      <div class="np-body planner-log np-log" ref=${ref} onScroll=${tail.onScroll}>
        ${!s.chat && html`<${PlannerWelcome} choose=${(text) => {
          setText(v ? v + '\n' + text : text);
          input.current?.focus();
        }} />`}
        ${s.chat && detailsPending && (detailsError
          ? html`<${DetailLoadError} label="planner detail" error=${detailsError} onRetry=${retryDetails} />`
          : html`<${TranscriptSkeleton} label="Syncing planner stream…" />`)}
        ${s.chat && !node && html`<${TranscriptSkeleton} label="Syncing planner stream…" />`}
        ${entries.map((turn) => html`<div class="planner-entry" key=${turn.i}>
          <${PlannerTurn} turn=${turn} model=${node?.model} compact=${phone} />
          ${turn.i === cardTurn ? card : (turn.hasFlow || turn.incomplete) && html`<div class="prop prop-note row-in">
            <${Icon} n="planner" s=${13} /> ${turn.incomplete ? 'Incomplete proposal' : turn.i < cardTurn ? `Earlier proposal · superseded by #${pad(cardTurn + 1)}` : 'Proposal details unavailable'}
          </div>`}
        </div>`)}
        ${!entries.some((turn) => turn.i === cardTurn) && card}
        ${(progress || sending) && html`<div class="live-line planner-live" role="status">
          <i class="spin" aria-hidden="true" /> <span class="live-text">${node?.progress?.activity || progress || 'Sending…'}</span>
          ${progress && node?.progress?.activity_events > 0 && html`<span class="dim">· ${node.progress.activity_events} events</span>`}
          <span class="live-flag">live</span>
        </div>`}
      </div>
      ${away && html`<button class="np-jump planner-jump" onClick=${tail.jump}>↓ new planner output</button>`}
    </div>
    <div class="steer planner-compose">
      <${DialogueComposer} planner input=${input} value=${v} onText=${setText} send=${send} disabled=${!canSend}>
        <div class="z-model">
          ${s.chat ? html`<span class="z-model-label" title=${node?.model}>${node ? node.harness + ' · ' + (node.model || 'default model') : 'Loading…'}</span>`
          : phone ? html`<label class="z-model-pick">
            <span>${pick ? pick.harness + ' · ' + pick.model : 'No planner models'}</span><${Icon} n="chevD" s=${16} />
            <select id="planner-model" aria-label="Planner model" value=${pick ? picks.indexOf(pick) : ''} disabled=${sending || !picks.length}
              onChange=${(e) => set({ plannerPick: picks[Number(e.target.value)] })}>
              ${picks.map((f, i) => html`<option value=${i}>${f.harness} · ${f.model}</option>`)}
            </select></label>`
          : html`<${PlannerModelSelect} picks=${picks} pick=${pick} disabled=${sending} onPick=${(f) => set({ plannerPick: f })} />`}
        </div>
      <//>
    </div>
  </div>`;
}

// ── right / dropdown: Attention inbox ──────────────────────────────────────
export { Reply };
function actionTitle(action) {
  if (isBatchAction(action)) return `${batchActionView(action).requester} proposes a subgraph of ${batchActionView(action).count} node${batchActionView(action).count === 1 ? '' : 's'}`;
  if (action.kind === 'spawn') return `${action.requested_by} proposes spawning ${action.task?.id || 'a node'}`;
  if (action.kind === 'feedback-iteration') return `${action.reviewer} proposes another iteration of ${action.target}`;
  return `${action.reviewer || action.requested_by} escalated a review gate`;
}
function ActionCard({ a }) {
  const action = a.action;
  const task = action.task;
  const batch = isBatchAction(action) ? batchActionView(action) : null;
  const findings = action.verdict?.findings || [];
  // `tasks` is the batch payload on spawn-batch; elsewhere it lists extra nodes for a review escalation.
  const proposed = batch ? [] : (action.tasks || action.proposed_tasks || []);
  const held = batch ? batch.held : (action.held_downstream || []);
  const decide = (e, fn) => { e.stopPropagation(); fn(); };
  return html`<div>
    <div class="ib-t"><${Icon} n="shield" s=${14} /> <b>${action.id}</b> ${actionTitle(action)}</div>
    ${batch && html`<div class="action-batch">
      ${batch.reason && html`<div class="action-detail">${batch.reason}</div>`}
      ${batch.count === 0 && html`<div class="action-detail">no proposed nodes</div>`}
      <ul class="action-tasks">${batch.rows.map((r) => html`<li key=${r.id}><b>${r.id}</b>${r.independent ? html` <span class="action-tag">independent</span>` : null} <span class="dim">${r.spec}</span>${r.summary ? html`<div class="action-detail">${r.summary}</div>` : null}</li>`)}</ul>
      ${batch.relations.length > 0 && html`<div class="action-detail"><span class="dim">relations:</span> ${batch.relations.join(' · ')}</div>`}
      ${batch.depth != null && html`<div class="action-detail"><span class="dim">depth:</span> ${batch.depth}</div>`}
    </div>`}
    ${action.kind === 'spawn' && html`<div class="action-detail">${task?.husky ? `husky ${task.husky} · ` : ''}${task?.harness || 'harness?'}${task?.reviews ? ` · reviews ${task.reviews}` : ''}<br />${firstLine(task?.in || '')}</div>`}
    ${action.kind === 'feedback-iteration' && html`<div class="action-detail">round ${action.round} verdict: ${action.verdict?.verdict}${action.verdict?.summary ? ` — ${action.verdict.summary}` : ''}</div>`}
    ${action.kind === 'review-escalation' && html`<div class="action-detail">${action.escalation_reason || action.reason || 'review escalation'}</div>`}
    ${findings.length > 0 && html`<ul class="action-findings">${findings.slice(0, 5).map((f) => html`<li><b>${f.severity}</b> ${f.file ? `${f.file}${f.line ? ':' + f.line : ''} — ` : ''}${f.message}</li>`)}</ul>`}
    ${proposed.length > 0 && html`<div class="action-detail">proposed: ${proposed.map((t) => t.id).join(', ')}</div>`}
    ${held.length > 0 && html`<div class="action-held">holding: ${held.join(', ')}</div>`}
    <div class="row-in">
      ${action.kind !== 'review-escalation' && html`<button class="btn pri" onClick=${(e) => decide(e, () => approveAction(action.id))}>${batch ? `Approve all ${batch.count}` : action.kind === 'feedback-iteration' ? 'Approve iteration' : 'Approve'}</button>
        <button class="btn" onClick=${(e) => decide(e, () => rejectAction(action.id))}>${batch ? 'Reject batch' : action.kind === 'feedback-iteration' ? 'Accept anyway' : 'Reject'}</button>`}
      ${action.kind === 'review-escalation' && html`<button class="btn pri" onClick=${(e) => decide(e, () => approveAction(action.id, { resolution: 'continue_downstream' }))}>Continue downstream</button>
        ${proposed.length > 0 && html`<button class="btn" onClick=${(e) => decide(e, () => approveAction(action.id, { resolution: 'spawn_extra_round' }))}>Run extra round</button>`}
        <button class="btn danger" onClick=${(e) => decide(e, () => rejectAction(action.id, 'review gate rejected by operator'))}>Stop branch</button>`}
    </div>
  </div>`;
}
function InboxQuestion({ a, runName }) {
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const submit = async (text) => {
    if (busyRef.current) return false;
    busyRef.current = true;
    setBusy(true);
    try { return await answer(a.node.id, text, a.q.id); }
    finally { busyRef.current = false; setBusy(false); }
  };
  const stop = (e) => e.stopPropagation();
  return html`<div class="ib-item k-question ask-card ask-inline" onClick=${() => focusNode(a.node.id)}>
    <div class="ask-h">
      <span class="ask-label"><${Icon} n="user" s=${13} /> ASK</span>
      <span class="ask-author"><b>${a.node.id}</b> is waiting for your answer</span>
      ${runName && html`<span class="ask-run">${runName}</span>`}
    </div>
    <div class="ask-q">${a.q.text}</div>
    ${a.q.options?.length > 0 && html`<div class="opts">${a.q.options.map((o) => html`<button type="button" class="chip btn-chip ask-chip" disabled=${busy}
      onClick=${(e) => { stop(e); submit(o); }} onKeyDown=${stop}>${o}</button>`)}</div>`}
    <${Reply} n=${a.node} q=${a.q} busy=${busy} onSend=${submit} stopPropagation />
  </div>`;
}
export function InboxList({ s }) {
  const items = attention();
  if (!items.length) return html`<div class="empty big"><${Icon} n="check" s=${18} /><br />Nothing needs you.</div>`;
  const runName = s?.snap?.flow_name || s?.flow?.name || '';
  return html`<div class="inbox">${items.map((a) => a.kind === 'question'
    ? html`<${InboxQuestion} key=${a.node.id + ':' + a.q.id} a=${a} runName=${runName} />`
    : a.kind === 'action' && a.action.kind === 'failover'
      ? html`<${FailoverDecisionCard} key=${a.action.id} action=${a.action} node=${s?.snap?.nodes?.[a.action.node]} runId=${s?.runId} runName=${runName} surface="inbox" onOpenNode=${(id) => focusNode(id, 'Transcript')} />`
      : html`<div class=${'ib-item k-' + a.kind} onClick=${() => a.node && focusNode(a.node.id)}>
      ${a.kind === 'action' && html`<${ActionCard} a=${a} />`}
      ${a.kind === 'failed' && html`<div class="ib-t"><${Icon} n="x" s=${14} /> <b>${a.node.id}</b> failed${a.node.exit_code != null ? ` · exit ${a.node.exit_code}` : ''}${a.node.optional ? html` <span class="dim">(optional)</span>` : ''}</div>
        <div class="dim clip">${firstLine(a.node.stderr || a.node.stderr_preview)}</div><div class="row-in"><${RerunMenu} n=${a.node} up=${false} /></div>`}
      ${a.kind === 'stale' && html`<div class="ib-t"><${Icon} n="clock" s=${14} /> ${a.nodes.map((n) => n.id).join(', ')} ${a.nodes.length > 1 ? 'are' : 'is'} stale</div>
        <div class="row-in"><button class="btn" onClick=${(e) => { e.stopPropagation(); rerunStale(); }}>Rerun stale</button></div>`}
    </div>`)}</div>`;
}
export const Inbox = ({ s }) => html`<div class="np"><${Head} title=${`Attention inbox (${attention().length})`}><button class="ib ph-x" onClick=${() => set({ right: null })}><${Icon} n="x" /></button><//><div class="np-body"><${InboxList} s=${s} /></div></div>`;
