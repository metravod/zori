import { html, render, useState, useEffect, useRef } from './vendor/preact-htm.js';
import { Login, authGateState } from './auth.js';
import { Analysis } from './compare.js';
import { Derby } from './derby.js';
import { S, set, useNow, closeAnalysis, closeDerby, useStore, boot, logout, toggle, attention, urgent, openQuestionCount, activePlannerProposal, proposalStatus, draftCount, hasPlannerNode, setOrchestration, runDrafts, rerunStale, undoLast, removeSelected, focusNode, addNode, nodes, newCanvas, savePipeline, saveSettings } from './store.js';
import { effectiveHuskies } from './husky.js';
import { Canvas, fitView, zoomBy, W, H } from './canvas.js';
import { Runs, Pipelines, Fleet, Artifacts, Timeline, Logs, NodePanel, Planner, Inbox, InboxList, addCentered } from './panels.js';
import { Icon, clock } from './icons.js';
import { Phone, initPhoneMode, phoneBack, phoneTop, runMeta } from './phone.js';
import { Version } from './version.js';

const TOOLS = {
  left: [['runs', 'Runs', 1], ['pipelines', 'Pipelines', 2], ['fleet', 'Fleet · harness × model', 3], ['artifacts', 'Artifacts', 4]],
  bottom: [['timeline', 'Timeline', 5], ['logs', 'Logs', 6]],
  right: [['node', 'Node', 7], ['planner', 'Planner (supermodel)', 8], ['inbox', 'Attention inbox', 9]],
};
const ALL = Object.entries(TOOLS).flatMap(([side, t]) => t.map(([id, title, k]) => ({ side, id, title, k })));

function StripBtn({ side, id, title, k, s, badge, dot }) {
  return html`<button class=${'sb' + (s[side] === id ? ' on' : '')} title=${`${title}  ⌥${k}${dot ? ` · proposal ${proposalStatus(dot)}` : ''}`} onClick=${() => toggle(side, id)}>
    <${Icon} n=${id} s=${17} w=${1.7} />${badge ? html`<b class="badge-n">${badge}</b>` : ''}${dot && html`<b class="badge-dot" />`}</button>`;
}
function Strip({ s, side }) {
  if (side === 'left') return html`<nav class="strip">${TOOLS.left.map((t) => html`<${StripBtn} side="left" id=${t[0]} title=${t[1]} k=${t[2]} s=${s} />`)}
    <span class="grow" />${TOOLS.bottom.map((t) => html`<${StripBtn} side="bottom" id=${t[0]} title=${t[1]} k=${t[2]} s=${s} />`)}</nav>`;
  return html`<nav class="strip r">${TOOLS.right.map((t) => html`<${StripBtn} side="right" id=${t[0]} title=${t[1]} k=${t[2]} s=${s}
    badge=${t[0] === 'inbox' ? attention().length : 0} dot=${t[0] === 'planner' ? activePlannerProposal() : null} />`)}</nav>`;
}
function Resizer({ side }) {
  const down = (e) => {
    e.preventDefault();
    const start = side === 'bottom' ? e.clientY : e.clientX, s0 = S.size[side];
    const mv = (ev) => {
      const d = side === 'bottom' ? start - ev.clientY : side === 'left' ? ev.clientX - start : start - ev.clientX;
      set({ size: { ...S.size, [side]: Math.max(180, Math.min(side === 'bottom' ? 560 : 720, s0 + d)) } });
    };
    const up = () => { removeEventListener('pointermove', mv); removeEventListener('pointerup', up); localStorage.setItem('zori-size', JSON.stringify(S.size)); };
    addEventListener('pointermove', mv); addEventListener('pointerup', up);
  };
  return html`<div class=${'rz rz-' + side} onPointerDown=${down} />`;
}
const PANELS = { runs: Runs, pipelines: Pipelines, fleet: Fleet, artifacts: Artifacts, timeline: Timeline, logs: Logs, node: NodePanel, planner: Planner, inbox: Inbox };
function Panel({ s, side }) {
  const P = PANELS[s[side]];
  const style = side === 'bottom' ? { height: s.size.bottom } : { width: s.size[side] };
  return html`<section class=${'panel p-' + side} style=${style} key=${s[side]}><${Resizer} side=${side} /><${P} s=${s} /></section>`;
}

function Title({ s }) {
  const [edit, setEdit] = useState(false);
  if (s.runId) return html`<h1 title=${s.runId}>${s.snap?.flow_name || s.runId}</h1>`;
  return edit
    ? html`<input class="inp title-in" autoFocus value=${s.flow.name} onInput=${(e) => set({ flow: { ...S.flow, name: e.target.value } })} onBlur=${() => setEdit(false)} onKeyDown=${(e) => e.key === 'Enter' && setEdit(false)} />`
    : html`<h1 class="editable" title="Rename" onClick=${() => setEdit(true)}>${s.flow.name} <span class="dim">✎</span></h1>`;
}
function FolderPicker({ cwd, onSave, onClose }) {
  const [value, setValue] = useState(cwd || '');
  const [error, setError] = useState('');
  const ref = useRef();
  const pending = useRef(false);
  const [saving, setSaving] = useState(false);
  useEffect(() => ref.current?.focus(), []);
  const close = () => { if (!pending.current) onClose?.(); };
  const submit = async () => {
    if (!value.trim() || pending.current) return;
    pending.current = true; setSaving(true); setError('');
    try { await onSave(value); onClose?.(); } catch (e) { setError(e.message || String(e)); }
    finally { pending.current = false; setSaving(false); }
  };
  return html`<div class="scrim" onPointerDown=${close}>
    <div class="picker" style=${{ marginTop: 120 }} onPointerDown=${(e) => e.stopPropagation()}>
      <div class="pk-in"><${Icon} n="folder" s=${14} /><input ref=${ref} disabled=${saving} placeholder="Project folder (absolute path)…" value=${value} onInput=${(e) => { setValue(e.target.value); setError(''); }} onKeyDown=${(e) => { if (e.key === 'Enter') submit(); if (e.key === 'Escape') close(); }} /></div>
      ${error && html`<div class="empty sm err">${error}</div>`}
      <div class="row-in pad"><button class="btn pri" disabled=${!value.trim() || saving} onClick=${submit}><${Icon} n="check" s=${11} /> Save</button>
        ${onClose && html`<button class="btn" disabled=${saving} onClick=${close}>Cancel</button>`}</div>
    </div></div>`;
}
const ORCH_MODES = [
  ['manual', 'Manual', 'Static graph only. Agents cannot spawn sub-tasks.'],
  ['assisted', 'Assisted', 'Agents propose sub-tasks; you approve them in Inbox.'],
  ['autonomous', 'Autonomous', 'Agents spawn and review automatically within guardrails.'],
];
const ORCH_LIMITS = [
  ['max_nodes', 'Max nodes', '12'],
  ['max_depth', 'Max depth', '3'],
  ['max_review_rounds', 'Review rounds', '2'],
  ['max_parallel', 'Max parallel', 'flow'],
  ['timeout_minutes', 'Timeout (min)', 'none'],
];
function OrchestrationMenu({ s }) {
  const [open, setOpen] = useState(false);
  const [showGuard, setShowGuard] = useState(false);
  const [huskyInput, setHuskyInput] = useState('');
  const orch = s.flow?.orchestration || {};
  const mode = orch.mode || 'manual';
  const allowed = orch.allowed_huskies || [];
  const hasGuardrails = ORCH_LIMITS.some(([k]) => orch[k] != null) || allowed.length > 0;
  const needsOrch = hasPlannerNode(s) && mode === 'manual';
  const modeInfo = ORCH_MODES.find(([m]) => m === mode) || ORCH_MODES[0];
  const knownHuskies = effectiveHuskies(s.huskies || [], s.builtinHuskies || []);
  const toggleOpen = () => {
    if (!open) {
      setHuskyInput(allowed.join(', '));
      setShowGuard(mode !== 'manual' || hasGuardrails);
    }
    setOpen(!open);
  };
  const pickMode = (m) => {
    setOrchestration({ mode: m });
    if (m !== 'manual') setShowGuard(true);
  };
  const toggleHusky = (name) => {
    const next = allowed.includes(name) ? allowed.filter((x) => x !== name) : [...allowed, name];
    setOrchestration({ allowed_huskies: next });
    setHuskyInput(next.join(', '));
  };
  const clearGuardrails = () => {
    setOrchestration({ max_nodes: '', max_depth: '', max_review_rounds: '', max_parallel: '', timeout_minutes: '', allowed_huskies: [] });
    setHuskyInput('');
  };
  return html`<span class="menu-wrap">
    <button class=${'btn orch-btn m-' + mode + (needsOrch ? ' needs-orch' : '')}
      title=${needsOrch ? 'Planner node detected — enable Assisted or Autonomous mode so zori spawn is allowed' : 'Orchestration mode & guardrails'}
      aria-expanded=${open}
      onClick=${toggleOpen}>
      <${Icon} n="branch" s=${12} /> ${modeInfo[1]}${needsOrch && html`<i class="orch-dot" aria-hidden="true" />`} <${Icon} n="chevD" s=${11} />
    </button>
    ${open && html`<div class="menu-scrim" onPointerDown=${() => setOpen(false)} />
      <div class="dropdown orch-pop" role="dialog" aria-label="Orchestration settings" onKeyDown=${(e) => e.key === 'Escape' && setOpen(false)}>
        <div class="dd-h"><${Icon} n="branch" s=${13} /> Orchestration<span class="grow" />
          ${hasGuardrails && html`<button class="orch-reset" onClick=${clearGuardrails}>Reset limits</button>`}</div>
        <div class="orch-modes" role="group" aria-label="Orchestration mode">
          ${ORCH_MODES.map(([m, label, desc]) => html`<button class=${'orch-pill m-' + m + (mode === m ? ' on' : '')}
            title=${desc} aria-pressed=${mode === m} onClick=${() => pickMode(m)}>${label}</button>`)}
        </div>
        <div class="orch-desc">${modeInfo[2]}</div>
        ${needsOrch && html`<div class="orch-hint">
          <span>Planner node needs Assisted or Autonomous mode for <code>zori spawn</code>.</span>
          <button class="btn pri" onClick=${() => pickMode('assisted')}>Enable Assisted</button>
        </div>`}
        <button class="orch-toggle" aria-expanded=${showGuard} onClick=${() => setShowGuard(!showGuard)}>
          <${Icon} n=${showGuard ? 'chevD' : 'chevR'} s=${11} /> Guardrails${hasGuardrails ? ' · active' : ''}
        </button>
        ${showGuard && html`<div class="orch-guard">
          <div class="orch-grid">
            ${ORCH_LIMITS.map(([key, label, ph]) => html`<label class="orch-field">
              <span>${label}</span>
              <input class="inp" type="number" min="1" step="1" placeholder=${ph}
                value=${orch[key] ?? ''}
                onInput=${(e) => setOrchestration({ [key]: e.target.value })} />
            </label>`)}
          </div>
          <div class="orch-huskies">
            <div class="orch-h-lbl"><span>Allowed huskies</span><span class="dim">empty = any</span></div>
            ${knownHuskies.length > 0 && html`<div class="orch-chips">
              ${knownHuskies.map((h) => html`<button type="button" class=${'orch-chip' + (allowed.includes(h.name) ? ' on' : '')}
                aria-pressed=${allowed.includes(h.name)} onClick=${() => toggleHusky(h.name)}>${h.name}</button>`)}
            </div>`}
            <input class="inp" type="text" placeholder="comma-separated husky names…"
              value=${huskyInput}
              onInput=${(e) => { setHuskyInput(e.target.value); setOrchestration({ allowed_huskies: e.target.value }); }}
              onBlur=${() => setHuskyInput((S.flow?.orchestration?.allowed_huskies || []).join(', '))} />
          </div>
        </div>`}
      </div>`}
  </span>`;
}
function Top({ s }) {
  const now = useNow(s.snap?.status === 'running');
  const { ns, done, elapsed } = runMeta(s, now);
  const u = attention().length, q = openQuestionCount(), dr = draftCount(), stale = ns.filter((n) => n.status === 'stale').length;
  const cwd = s.settings?.default_cwd;
  const [showPicker, setShowPicker] = useState(false);
  return html`<header class="top">
    <div class="logo">ZORI<i /></div>
    <${Version} s=${s} />
    <div class="run-t"><div class="crumb">${s.runId ? (s.snap?.status || 'loading') + ' run' : 'draft canvas'} ›</div><${Title} s=${s} /></div>
    ${s.runId && html`<div class="run-m"><div class="prog"><i style=${{ width: `${ns.length ? (done / ns.length) * 100 : 0}%` }} /></div><span>${done}/${ns.length} done</span>
      <span class="sep" /><span><${Icon} n="clock" s=${13} /> ${clock(Math.max(0, elapsed))}</span>
      <span class="sep" /><span class=${'conn c-' + s.conn}>● ${s.conn}</span></div>`}
    <span class="grow" />
    ${!s.runId && html`<${OrchestrationMenu} s=${s} />`}
    <button class="btn" title="Project folder" onClick=${() => setShowPicker(true)}><${Icon} n="folder" s=${12} /> ${cwd || 'Choose project folder'}</button>
    ${dr > 0 && html`<button class="btn go" onClick=${() => runDrafts()}><${Icon} n="play" s=${12} /> ${s.runId ? `Run ${dr} new` : `Run flow (${dr})`}</button>`}
    ${!s.runId && dr > 0 && html`<button class="btn" onClick=${savePipeline}><${Icon} n="artifacts" s=${13} /> Save</button>`}
    ${stale > 0 && html`<button class="btn" onClick=${rerunStale}><${Icon} n="refresh" s=${13} /> Rerun stale (${stale})</button>`}
    <span class="menu-wrap"><button class=${'btn need' + (q ? ' hot' : '')} onClick=${() => set({ inbox: !s.inbox })}><${Icon} n="user" s=${13} /> ${u} need you <${Icon} n="chevD" s=${11} /></button>
      ${s.inbox && html`<div class="dropdown" onPointerLeave=${() => set({ inbox: false })}><div class="dd-h"><${Icon} n="inbox" s=${13} /> Attention inbox (${u})</div><${InboxList} s=${s} /></div>`}</span>
    <button class="btn kbd-btn" onClick=${() => set({ palette: '' })}><kbd>⌘K</kbd> Commands</button>
    ${s.auth?.enabled && s.auth.authenticated && html`<button class="btn" title="Sign out" onClick=${logout}><${Icon} n="logout" s=${12} /> Sign out</button>`}
    ${showPicker && html`<${FolderPicker} cwd=${cwd} onSave=${(v) => saveSettings(v)} onClose=${() => setShowPicker(false)} />`}
  </header>`;
}

function StatusBar({ s }) {
  return html`<footer class="status"><span><i class=${'dot ' + (s.harnesses.length ? 'st-done' : 'st-failed')} /> zori ui · ${location.host}</span>
    ${s.snap?.out_dir && html`<span title="run directory">${s.snap.out_dir}</span>`}
    <span class="grow" />
    <span>${Math.round(s.view.k * 100)}%</span><span>⌘Z undo · ⌫ delete · F fit · ⌥1–9 panels</span></footer>`;
}

function DragGhost({ d, k }) {
  if (!d) return null;
  const style = d.over ? { left: d.cx - 28 * k, top: d.cy - (H / 2) * k, width: W * k, height: H * k } : { left: d.cx + 10, top: d.cy - 14 };
  return html`<div class=${'ghost' + (d.over ? ' card-like' : '')} style=${style}>
    <div class="g-in" style=${d.over ? { transform: `scale(${k})`, width: W, height: H } : null}>
      <b>${d.harness}</b><span>${d.model || 'default model'}</span>${d.over && html`<div class="g-lines"><i /><i /><i /></div>`}</div></div>`;
}

function Picker({ title, items, onPick, onClose, style, cls = '' }) {
  const [q, setQ] = useState(''), [i, setI] = useState(0);
  const inp = useRef();
  useEffect(() => inp.current?.focus(), []);
  const list = items.filter((it) => it.label.toLowerCase().includes(q.toLowerCase())).slice(0, 14);
  const key = (e) => {
    if (e.key === 'ArrowDown') setI((i + 1) % Math.max(1, list.length)), e.preventDefault();
    else if (e.key === 'ArrowUp') setI((i - 1 + list.length) % Math.max(1, list.length)), e.preventDefault();
    else if (e.key === 'Enter' && list[i]) onPick(list[i]);
    else if (e.key === 'Escape') onClose();
  };
  return html`<div class=${'picker ' + cls} style=${style} onPointerDown=${(e) => e.stopPropagation()}>
    <div class="pk-in"><${Icon} n="search" s=${14} /><input ref=${inp} placeholder=${title} value=${q} onInput=${(e) => { setQ(e.target.value); setI(0); }} onKeyDown=${key} /></div>
    <div class="pk-list">${list.map((it, j) => html`<button class=${j === i ? 'on' : ''} onMouseEnter=${() => setI(j)} onClick=${() => onPick(it)}>
      ${it.icon && html`<${Icon} n=${it.icon} s=${13} />`}<span>${it.label}</span>${it.hint && html`<kbd>${it.hint}</kbd>`}</button>`)}
      ${!list.length && html`<div class="empty">no match</div>`}</div></div>`;
}
const fleetItems = () => {
  const seen = new Set(), out = [];
  for (const f of S.fleet) out.push({ label: `${f.harness} · ${f.model}`, h: f.harness, m: f.model, icon: 'star' }), seen.add(`${f.harness}/${f.model}`);
  for (const h of S.harnesses) {
    const list = S.models[h.id]?.models || [];
    if (!h.supports_model || !list.length) out.push({ label: `${h.id} · default model`, h: h.id, m: null, icon: 'fleet' });
    for (const m of list) if (!seen.has(`${h.id}/${m}`)) out.push({ label: `${h.id} · ${m}`, h: h.id, m, icon: 'fleet' });
  }
  return out;
};
function Palette({ s }) {
  const items = [
    { label: `Run new nodes (${draftCount()})`, icon: 'play', run: () => runDrafts() },
    { label: 'New canvas', icon: 'plus', run: newCanvas },
    { label: 'Save canvas as pipeline', icon: 'artifacts', run: savePipeline },
    { label: 'Rerun stale', icon: 'refresh', run: rerunStale },
    { label: 'Fit graph to view', icon: 'fit', hint: 'F', run: fitView },
    { label: 'Undo', icon: 'undo', hint: '⌘Z', run: undoLast },
    ...(s.auth?.enabled && s.auth.authenticated ? [{ label: 'Sign out', icon: 'logout', run: logout }] : []),
    ...ALL.map((t) => ({ label: `Toggle ${t.title}`, icon: t.id, hint: `⌥${t.k}`, run: () => toggle(t.side, t.id) })),
    ...nodes().map((n) => ({ label: `Go to node: ${n.id}`, icon: 'node', run: () => focusNode(n.id) })),
    ...s.runs.filter((r) => !r.chat_title).slice(0, 20).map((r) => ({ label: `Open run: ${r.flow_name} (${r.status})`, icon: 'runs', run: () => import('./store.js').then((m) => m.openRun(r.run_id)) })),
    ...fleetItems().map((f) => ({ ...f, label: `Add node: ${f.label}`, run: () => addCentered(f.h, f.m) })),
  ];
  return html`<div class="scrim" onPointerDown=${() => set({ palette: null })}><${Picker} cls="palette" title="Type a command, node, run or model…" items=${items}
    onPick=${(it) => { set({ palette: null }); it.run(); }} onClose=${() => set({ palette: null })} /></div>`;
}
function QuickAdd({ q }) {
  return html`<div class="scrim clear" onPointerDown=${() => set({ quick: null })}><${Picker} cls="quick" title=${q.from ? `new node fed by ${q.from}…` : 'add node: harness or model…'}
    items=${fleetItems()} style=${{ left: Math.min(q.cx, innerWidth - 300), top: Math.min(q.cy, innerHeight - 360) }}
    onPick=${(f) => { set({ quick: null }); addNode({ harness: f.h, model: f.m, x: Math.round(q.x / 10) * 10, y: Math.round(q.y / 10) * 10, from: q.from }); }}
    onClose=${() => set({ quick: null })} /></div>`;
}

const PHONE_PARTS = { Title, FolderPicker, Analysis, Derby };
function App() {
  const s = useStore();
  const [bootPickerOpen, setBootPickerOpen] = useState(false);
  useEffect(() => { const u = urgent(); const name = s.snap?.flow_name || s.flow.name; document.title = u ? `(${u}) zori · ${name}` : `zori · ${name}`; });
  useEffect(() => { if (s.settings && s.settings.default_cwd == null && !s.settingsLoading) setBootPickerOpen(true); }, [s.settings?.default_cwd]);
  const gate = authGateState(s.auth);
  if (gate === 'checking') return html`<div class="auth-screen"><div class="logo">ZORI<i /></div></div>`;
  if (gate === 'login') return html`<${Login} s=${s} />`;
  if (s.narrow) return html`<${Phone} s=${s} parts=${PHONE_PARTS} />`;
  return html`<div class=${'app' + (s.drag ? ' dragging' : '')}>
    <${Top} s=${s} />
    <div class="main">
      <${Strip} s=${s} side="left" />
      ${s.left && html`<${Panel} s=${s} side="left" />`}
      <div class="center">
        <div class="stage"><${Canvas} s=${s} /></div>
        ${s.bottom && html`<${Panel} s=${s} side="bottom" />`}
      </div>
      ${s.right && html`<${Panel} s=${s} side="right" />`}
      <${Strip} s=${s} side="right" />
    </div>
    ${s.derby && html`<${Derby} key=${s.derby.node} s=${s} />`}
    ${s.analysis && html`<${Analysis} key=${s.analysis.node} s=${s} />`}
    <${StatusBar} s=${s} />
    <${DragGhost} d=${s.drag} k=${s.view.k} />
    ${s.palette != null && html`<${Palette} s=${s} />`}
    ${s.quick && html`<${QuickAdd} q=${s.quick} />`}
    ${s.toast && html`<div class=${'toast t-' + s.toast.kind} key=${s.toast.at}>${s.toast.text}</div>`}
    ${bootPickerOpen && html`<${FolderPicker} cwd=${''} onSave=${(v) => saveSettings(v).then(() => setBootPickerOpen(false))} onClose=${null} />`}
  </div>`;
}

addEventListener('keydown', (e) => {
  if (authGateState(S.auth) !== 'ready') return;
  if (S.analysis && (!S.narrow || phoneTop(S.m)?.v === 'analysis')) {
    if (e.key === 'Escape') { e.preventDefault(); S.narrow ? phoneBack() : closeAnalysis(); }
    return;
  }
  if (S.derby && (!S.narrow || phoneTop(S.m)?.v === 'derby')) {
    if (e.key === 'Escape') { e.preventDefault(); S.narrow ? phoneBack() : closeDerby(); }
    return;
  }
  const typing = /INPUT|TEXTAREA|SELECT/.test(document.activeElement?.tagName);
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') { e.preventDefault(); return set({ palette: S.palette == null ? '' : null }); }
  if (e.key === 'Escape') return set({ palette: null, quick: null, inbox: false, ...(typing ? {} : { sel: [], selEdge: null }) });
  if (e.altKey && /^Digit[1-9]$/.test(e.code)) { const t = ALL.find((x) => x.k === +e.code.slice(5)); e.preventDefault(); return toggle(t.side, t.id); }
  if (typing) return;
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); return undoLast(); }
  if (e.key === 'Backspace' || e.key === 'Delete') return removeSelected();
  if (e.key === 'f' || e.key === 'F') return fitView();
  if (e.key === '+' || e.key === '=') return zoomBy(1.2);
  if (e.key === '-') return zoomBy(1 / 1.2);
});

try { const sz = JSON.parse(localStorage.getItem('zori-size') || 'null'); if (sz) S.size = { ...S.size, ...sz }; } catch { /* default sizes */ }
initPhoneMode();
render(html`<${App} />`, document.getElementById('app'));
boot();
