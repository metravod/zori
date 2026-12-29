import { html, render, useState, useEffect, useRef } from './vendor/preact-htm.js';
import { TeamChat, CrewHeader, memberChoices } from './crew.js';
import { Login, authGateState } from './auth.js';
import { Analysis } from './compare.js';
import { Derby } from './derby.js';
import {
  S, set, isCrew, newCrew, showCrewChat, useNow, closeAnalysis, closeDerby, useStore, boot, logout, toggle, select,
  setCenterView, setFocusCanvas, toggleRail, attention, urgent,
  activePlannerProposal, proposalStatus, draftCount, hasPlannerNode, setOrchestration,
  runDrafts, rerunStale, rerun, stopRun, openAnalysis, openDerby, showPlanner,
  undoLast, removeSelected, focusNode, addNode, nodes, newCanvas, openRun, openPipeline, refreshPipelines, savePipeline, saveTeamTemplate, saveSettings,
} from './store.js';
import { effectiveHuskies } from './husky.js';
import { FailoverPolicyEditor, openFailoverForNode, failureClassLabel, failoverVerdictLabel, pendingFailoverBlockers, formatPendingFailoverLabel } from './failover.js';
import { Canvas, activityOf, canvasApi, fitView, toWorld, zoomBy, W, H } from './canvas.js';
import { compactModelName } from './graph.js';
import { MemberDrawer, Runs, Pipelines, Fleet, Artifacts, Timeline, Logs, NodePanel, Planner, Inbox, addCentered, usePlannerComposer } from './panels.js';
import { Icon, STATUS, clock, dur, size, liveNode, nonBypassMode, nowSecs, runSecs, MODE_BADGE } from './icons.js';
import { Phone, initPhoneMode, phoneBack, phoneTop, runMeta, runStatus } from './phone.js';
import { Version } from './version.js';
import { showZymi } from './zymi.js';
import {
  DESKTOP_RAIL_RANGE, DESKTOP_INSPECTOR_RANGE,
  crewBadge, clampPaneWidth, desktopLayoutMode, runConfigSummary, filterRuns,
  filterRunsBySection, filterFlowsForSection, normalizeLeftSection, specialViewNodes,
} from './desktop.js';

const TOOLS = {
  left: [['teams', 'Teams', 1], ['pipelines', 'Pipelines', 2], ['research', 'Research', 3], ['fleet', 'Fleet · harness × model', 4], ['artifacts', 'Artifacts', 5]],
  bottom: [['timeline', 'Timeline', null], ['logs', 'Logs', 6]],
  right: [['node', 'Node', 7], ['planner', 'Planner (supermodel)', 8], ['inbox', 'Attention inbox', 9]],
};
const ALL = Object.entries(TOOLS).flatMap(([side, t]) => t.map(([id, title, k]) => ({ side, id, title, k })));
const PANELS = { 'crew-chat': TeamChat, runs: Runs, pipelines: Pipelines, fleet: Fleet, artifacts: Artifacts, timeline: Timeline, logs: Logs, node: NodePanel, planner: Planner, inbox: Inbox };

const SIZE_STORAGE_KEY = 'zori-desktop-size';
function persistSizes() {
  try {
    localStorage.setItem(SIZE_STORAGE_KEY, JSON.stringify({
      rail: S.size.rail,
      bottom: S.size.bottom,
      right: S.size.right,
      left: normalizeLeftSection(S.left),
    }));
  } catch { /* ignore storage errors */ }
}
function openLeftSection(id) {
  const next = normalizeLeftSection(id);
  if (isCrew() && next === 'artifacts') return showCrewChat('Files');
  set({ left: next, railCollapsed: false, focusCanvas: false });
  persistSizes();
}

function useViewportWidth() {
  const [w, setW] = useState(() => (typeof innerWidth === 'number' ? innerWidth : 1364));
  useEffect(() => {
    const onResize = () => setW(innerWidth);
    addEventListener('resize', onResize);
    return () => removeEventListener('resize', onResize);
  }, []);
  return w;
}

function Resizer({ side }) {
  const onDown = (e) => {
    e.preventDefault();
    const target = e.currentTarget;
    target.setPointerCapture?.(e.pointerId);
    const parent = target.parentElement;
    const rect = parent?.getBoundingClientRect();
    const start = side === 'bottom' ? e.clientY : e.clientX;
    const s0 = side === 'bottom'
      ? (S.size.bottom || rect?.height || 232)
      : side === 'rail'
        ? (S.size.rail || rect?.width || 241)
        : (S.size.right || rect?.width || 439);
    const mv = (ev) => {
      const d = side === 'bottom' ? start - ev.clientY : side === 'rail' ? ev.clientX - start : start - ev.clientX;
      const next = side === 'bottom'
        ? Math.max(160, Math.min(560, Math.round(s0 + d)))
        : side === 'rail'
          ? clampPaneWidth(s0 + d, DESKTOP_RAIL_RANGE, innerWidth)
          : clampPaneWidth(s0 + d, DESKTOP_INSPECTOR_RANGE, innerWidth);
      set({ size: { ...S.size, [side]: next } });
    };
    const up = () => {
      removeEventListener('pointermove', mv);
      removeEventListener('pointerup', up);
      persistSizes();
    };
    addEventListener('pointermove', mv);
    addEventListener('pointerup', up);
  };
  const onReset = () => {
    if (side === 'bottom') return;
    set({ size: { ...S.size, [side]: 0 } });
    persistSizes();
  };
  return html`<div class=${'rz rz-' + side} title=${side === 'bottom' ? 'Drag to resize' : 'Drag to resize · double-click to reset'}
    onPointerDown=${onDown} onDblClick=${onReset} />`;
}

function BottomPanel({ s }) {
  const P = PANELS[s.bottom];
  if (!P) return null;
  return html`<section class="panel p-bottom" style=${{ height: s.size.bottom }} key=${s.bottom}>
    <${Resizer} side="bottom" />
    <${P} s=${s} onSelectNode=${(id) => focusNode(id)} />
  </section>`;
}

function Title({ s }) {
  const [edit, setEdit] = useState(false);
  if (s.runId) return html`<h1 class="cut" title=${s.runId}>${s.snap?.flow_name || s.runId}</h1>`;
  return edit
    ? html`<input class="inp title-in" autoFocus value=${s.flow.name} onInput=${(e) => set({ flow: { ...S.flow, name: e.target.value } })} onBlur=${() => setEdit(false)} onKeyDown=${(e) => e.key === 'Enter' && setEdit(false)} />`
    : html`<h1 class="editable cut" title="Rename" onClick=${() => setEdit(true)}>${s.flow.name} <span class="dim">✎</span></h1>`;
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
  ['max_nodes', 'Max nodes', 'default'],
  ['max_depth', 'Max depth', 'default'],
  ['max_review_rounds', 'Review rounds', 'default'],
  ['max_parallel', 'Max parallel', 'flow'],
  ['timeout_minutes', 'Timeout (min)', 'none'],
];

function RunConfigMenu({ s, onOpenFolder }) {
  const [open, setOpen] = useState(false);
  const [showGuard, setShowGuard] = useState(false);
  const [huskyInput, setHuskyInput] = useState('');
  const cfg = runConfigSummary(s);
  const orch = s.flow?.orchestration || {};
  const mode = cfg.orchestration.mode;
  const allowed = cfg.orchestration.allowedHuskies;
  const hasGuardrails = ORCH_LIMITS.some(([k]) => orch[k] != null) || allowed.length > 0;
  const needsOrch = cfg.isDraft && hasPlannerNode(s) && mode === 'manual';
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
    if (!cfg.isDraft) return;
    setOrchestration({ mode: m });
    if (m !== 'manual') setShowGuard(true);
  };
  const toggleHusky = (name) => {
    if (!cfg.isDraft) return;
    const next = allowed.includes(name) ? allowed.filter((x) => x !== name) : [...allowed, name];
    setOrchestration({ allowed_huskies: next });
    setHuskyInput(next.join(', '));
  };
  const clearGuardrails = () => {
    if (!cfg.isDraft) return;
    setOrchestration({ max_nodes: '', max_depth: '', max_review_rounds: '', max_parallel: '', timeout_minutes: '', allowed_huskies: [] });
    setHuskyInput('');
  };

  const parallelLabel = cfg.effectiveParallel != null ? ` · ${cfg.effectiveParallel} parallel` : '';
  const wd = cfg.watchdog;
  const val = (x, fallback = 'Default') => (x == null ? fallback : String(x));
  const boolVal = (x) => (x == null ? 'Default' : x ? 'On' : 'Off');

  return html`<span class="menu-wrap">
    <button type="button" class=${'run-config m-' + mode + (needsOrch ? ' needs-orch' : '')}
      title=${needsOrch ? 'Planner node detected — enable Assisted or Autonomous mode so zori spawn is allowed' : 'Run configuration, orchestration & limits'}
      aria-label=${`Run configuration: ${mode}${parallelLabel}`}
      aria-expanded=${open}
      onClick=${toggleOpen}>
      <${Icon} n="branch" s=${13} />
      <span>${mode}</span>
      ${parallelLabel && html`<span class="parallel">${parallelLabel}</span>`}
      ${needsOrch && html`<i class="orch-dot" aria-hidden="true" />`}
      <${Icon} n="chevD" s=${12} />
    </button>
    ${open && html`<div class="menu-scrim" onPointerDown=${() => setOpen(false)} />
      <div class="dropdown orch-pop d-run-cfg" role="dialog" aria-label="Run configuration" onKeyDown=${(e) => e.key === 'Escape' && setOpen(false)}>
        <div class="dd-h">
          <${Icon} n="branch" s=${13} />
          <span>Run configuration</span>
          <span class="grow" />
          <span class=${'d-cfg-badge' + (cfg.locked ? ' locked' : '')}>${cfg.locked ? 'Locked at start' : 'Draft'}</span>
        </div>

        <div class="d-cfg-list">
          <div class="d-cfg-row">
            <span>Project folder${cfg.projectFolderSource ? ` (${cfg.projectFolderSource})` : ''}</span>
            <b class="cut" title=${cfg.projectFolder || 'Not set'}>${cfg.projectFolder || 'Not set'}</b>
            ${cfg.isDraft && html`<button type="button" class="d-cfg-link" onClick=${() => { setOpen(false); onOpenFolder(); }}>Change</button>`}
          </div>
          <div class="d-cfg-row"><span>Permission mode</span><b>${cfg.permissionMode || 'Default (bypass)'}</b></div>
          <div class="d-cfg-row"><span>Parallelism</span><b>${cfg.effectiveParallel != null ? cfg.effectiveParallel : 'Default (level width)'}</b></div>
          <div class="d-cfg-row"><span>Task timeout</span><b>${cfg.defaultTimeoutSecs != null ? `${cfg.defaultTimeoutSecs}s` : 'Default'}</b></div>
          <div class="d-cfg-row"><span>Watchdog nudges</span><b>${val(wd?.nudges)}</b></div>
          <div class="d-cfg-row"><span>Retries</span><b>${val(wd?.retry)}</b></div>
          ${wd?.ask != null && html`<div class="d-cfg-row"><span>Ask protocol</span><b>${boolVal(wd.ask)}</b></div>`}
          ${wd?.unattended != null && html`<div class="d-cfg-row"><span>Unattended</span><b>${boolVal(wd.unattended)}</b></div>`}
          ${wd?.extendOnProgress != null && html`<div class="d-cfg-row"><span>Extend on progress</span><b>${boolVal(wd.extendOnProgress)}</b></div>`}
          ${wd?.askTimeoutSecs != null && html`<div class="d-cfg-row"><span>Ask timeout</span><b>${wd.askTimeoutSecs}s</b></div>`}
        </div>

        ${cfg.isDraft ? html`<div class="d-cfg-sec">
          <div class="d-cfg-sec-h">
            <span>Orchestration</span>
            ${hasGuardrails && html`<button type="button" class="orch-reset" onClick=${clearGuardrails}>Reset limits</button>`}
          </div>
          <div class="orch-modes" role="group" aria-label="Orchestration mode">
            ${ORCH_MODES.map(([m, label, desc]) => html`<button type="button" class=${'orch-pill m-' + m + (mode === m ? ' on' : '')}
              title=${desc} aria-pressed=${mode === m} onClick=${() => pickMode(m)}>${label}</button>`)}
          </div>
          <div class="orch-desc">${modeInfo[2]}</div>
          ${needsOrch && html`<div class="orch-hint">
            <span>Planner node needs Assisted or Autonomous mode for <code>zori spawn</code>.</span>
            <button type="button" class="btn pri" onClick=${() => pickMode('assisted')}>Enable Assisted</button>
          </div>`}
          <button type="button" class="orch-toggle" aria-expanded=${showGuard} onClick=${() => setShowGuard(!showGuard)}>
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
        </div>` : html`<div class="d-cfg-sec">
          <div class="d-cfg-sec-h"><span>Orchestration</span><span class="dim">${mode}</span></div>
          <div class="d-cfg-list">
            <div class="d-cfg-row"><span>Max nodes</span><b>${val(cfg.orchestration.maxNodes)}</b></div>
            <div class="d-cfg-row"><span>Max depth</span><b>${val(cfg.orchestration.maxDepth)}</b></div>
            <div class="d-cfg-row"><span>Review rounds</span><b>${val(cfg.orchestration.maxReviewRounds)}</b></div>
            ${cfg.orchestration.timeoutMinutes != null && html`<div class="d-cfg-row"><span>Timeout</span><b>${cfg.orchestration.timeoutMinutes} min</b></div>`}
            <div class="d-cfg-row"><span>Allowed huskies</span><b>${allowed.length ? allowed.join(', ') : 'Any'}</b></div>
          </div>
          <div class="d-cfg-note">Run-level settings were fixed when the run started.</div>
        </div>`}
        <${FailoverPolicyEditor} s=${s} />
      </div>`}
  </span>`;
}

const runSt = (s) => ({ completed: 'done', failed: 'failed', running: 'running', created: 'pending' }[s] || s);
const shortAgo = (t) => {
  if (!t) return '';
  const s = Math.max(0, nowSecs() - t);
  return s < 60 ? 'now' : s < 3600 ? `${Math.floor(s / 60)}m` : s < 86400 ? `${Math.floor(s / 3600)}h` : `${Math.floor(s / 86400)}d`;
};

function DesktopRail({ s, folded, onOpenFolder, inert = false }) {
  const [query, setQuery] = useState('');
  const searchRef = useRef();
  const teamRuns = filterRunsBySection(s.runs, 'team');
  const teamTemplates = filterFlowsForSection(s.pipelines, 'teams');
  const pipelineRuns = filterRunsBySection(s.runs, 'pipeline', query);
  const researchRuns = filterRunsBySection(s.runs, 'research');
  const cwd = s.settings?.default_cwd;
  const leftTool = normalizeLeftSection(s.left);

  const openLeft = (id) => openLeftSection(id);
  const focusSearch = () => {
    openLeftSection('pipelines');
    requestAnimationFrame(() => searchRef.current?.focus());
  };

  return html`<aside class=${'d-rail' + (folded ? ' is-folded' : '')} aria-label="Workspace sidebar" inert=${inert}>
    ${!folded && html`<${Resizer} side="rail" />`}
    <div class="d-brand">
      <span class="d-brand-mark"><button type="button" class="z-lead" aria-label="Zori" aria-haspopup="dialog" onClick=${showZymi}></button><span class="z-word">zori</span></span>
      <button type="button" class="d-icon" title=${folded ? 'Show sidebar' : 'Collapse sidebar'}
        aria-label=${folded ? 'Show sidebar' : 'Collapse sidebar'} aria-expanded=${!folded}
        onClick=${() => toggleRail(!folded)}><${Icon} n="pane" s=${18} /></button>
    </div>

    <div class="crew-new" role="group" aria-label="New run">
      <button type="button" class="d-primary d-create" title="New Pipeline" aria-label="New Pipeline"
        onClick=${() => { newCanvas(); setCenterView('graph'); }}>
        <${Icon} n="pipelinePlus" s=${18} w=${2} /><span>Pipeline</span>
      </button>
      <button type="button" class="d-primary d-create" title="New Crew" aria-label="New Crew" onClick=${newCrew}>
        <${Icon} n="usersPlus" s=${18} w=${2} /><span>Crew</span>
      </button>
    </div>

    <nav class="d-nav" aria-label="Primary navigation">
      <button type="button" title="Teams  ⌥1" class=${leftTool === 'teams' ? 'active' : ''}
        aria-current=${leftTool === 'teams' ? 'page' : undefined}
        onClick=${() => openLeft('teams')}>
        <${Icon} n="teams" s=${18} /><span>Teams</span>
      </button>
      <button type="button" title="Pipelines  ⌥2" class=${leftTool === 'pipelines' ? 'active' : ''}
        aria-current=${leftTool === 'pipelines' ? 'page' : undefined}
        onClick=${() => openLeft('pipelines')}>
        <${Icon} n="pipelines" s=${18} /><span>Pipelines</span>
      </button>
      <button type="button" title="Research  ⌥3" class=${leftTool === 'research' ? 'active' : ''}
        aria-current=${leftTool === 'research' ? 'page' : undefined}
        onClick=${() => openLeft('research')}>
        <${Icon} n="research" s=${18} /><span>Research</span>
      </button>
      <button type="button" title="Fleet · harness × model  ⌥4" class=${leftTool === 'fleet' ? 'active' : ''}
        aria-current=${leftTool === 'fleet' ? 'page' : undefined}
        onClick=${() => openLeft('fleet')}>
        <${Icon} n="fleet" s=${18} /><span>Fleet</span>
      </button>
      <button type="button" title="Run Artifacts  ⌥5" class=${leftTool === 'artifacts' ? 'active' : ''}
        aria-current=${leftTool === 'artifacts' ? 'page' : undefined}
        onClick=${() => openLeft('artifacts')}>
        <${Icon} n="artifacts" s=${18} /><span>Artifacts</span>
      </button>
    </nav>

    ${!folded && (leftTool === 'teams' ? html`<div class="d-rail-split">
      <div class="d-recent d-rail-sec">
        <div class="d-recent-head"><span>Active</span></div>
        <div class="d-recent-list">
          ${teamRuns.map((r) => html`<button type="button" key=${r.run_id}
            class=${'d-run-row' + (r.run_id === s.runId ? ' current' : '')}
            title=${`${r.flow_name} · ${crewBadge(r) || r.status} · ${r.nodes} members`}
            onClick=${() => openRun(r.run_id)}>
            <i class=${'dot st-' + runSt(r.status)} />
            <span class="cut">${r.flow_name}<small class="crew-label">${crewBadge(r)}</small></span>
            <small>${shortAgo(r.activity_at ?? r.updated_at)}</small>
          </button>`)}
          ${!teamRuns.length && html`<div class="empty sm">No active teams yet</div>`}
        </div>
      </div>
      <div class="d-recent d-rail-sec">
        <div class="d-recent-head">
          <span>Templates</span>
          <button type="button" class="d-icon sm" title="Refresh templates" aria-label="Refresh team templates" onClick=${refreshPipelines}>
            <${Icon} n="refresh" s=${13} />
          </button>
        </div>
        <div class="d-recent-list">
          ${teamTemplates.map((p) => html`<button type="button" key=${p.path}
            class=${'d-run-row' + (s.pipelinePath === p.path && !s.runId ? ' current' : '')}
            title=${p.path}
            onClick=${() => openPipeline(p.path)}>
            <${Icon} n="teams" s=${13} />
            <span class="cut">${p.name.replace(/\.ya?ml$/, '')}</span>
            <small>${shortAgo(p.modified)}</small>
          </button>`)}
          ${!teamTemplates.length && html`<div class="empty sm">No saved team templates</div>`}
        </div>
      </div>
    </div>` : leftTool === 'pipelines' ? html`<div class="d-rail-split">
      <div class="d-recent d-rail-sec">
        <div class="d-recent-head">
          <span>Recent runs</span>
          <button type="button" class="d-icon sm" title="Search runs" aria-label="Search runs" onClick=${focusSearch}>
            <${Icon} n="search" s=${14} />
          </button>
        </div>
        <div class="d-search-wrap">
          <${Icon} n="search" s=${13} />
          <input ref=${searchRef} type="search" class="d-search" placeholder="Search runs…" aria-label="Search runs"
            value=${query} onInput=${(e) => setQuery(e.target.value)} />
        </div>
        <div class="d-recent-list">
          ${pipelineRuns.map((r) => html`<button type="button" key=${r.run_id}
            class=${'d-run-row' + (r.run_id === s.runId ? ' current' : '')}
            title=${`${r.flow_name} · ${r.status} · ${r.nodes} nodes`}
            onClick=${() => openRun(r.run_id)}>
            <i class=${'dot st-' + runSt(r.status)} />
            <span class="cut">${r.flow_name}</span>
            <small>${shortAgo(r.activity_at ?? r.updated_at)}</small>
          </button>`)}
          ${!pipelineRuns.length && html`<div class="empty sm">${query ? 'No matching runs' : 'No runs yet'}</div>`}
        </div>
      </div>
      <div class="d-rail-tool d-rail-sub-tool">
        <${Pipelines} s=${s} title="Templates" />
      </div>
    </div>` : leftTool === 'research' ? html`<div class="d-recent">
      <div class="d-recent-head"><span>Research</span></div>
      <div class="d-recent-list">
        ${researchRuns.map((r) => html`<button type="button" key=${r.run_id}
          class=${'d-run-row' + (r.run_id === s.runId ? ' current' : '')}
          title=${`${r.flow_name} · ${r.status}${r.origin?.runs?.length ? ` · ${r.origin.runs.length} runs` : ''}`}
          onClick=${() => openRun(r.run_id)}>
          <i class=${'dot st-' + runSt(r.status)} />
          <span class="cut">${r.flow_name}</span>
          <small>${shortAgo(r.activity_at ?? r.updated_at)}</small>
        </button>`)}
        ${!researchRuns.length && html`<div class="d-research-empty">
          <p>Compare whole pipeline runs with a blind Derby judge:</p>
          <code>zori derby --runs a,b</code>
          <p><a href="https://github.com/metravod/zori/blob/main/docs/compare-and-derby.md" target="_blank" rel="noopener noreferrer">docs/compare-and-derby.md</a></p>
          <small class="dim">Repeatable experiments arrive in P1.</small>
        </div>`}
      </div>
    </div>` : html`<div class="d-rail-tool">
      ${leftTool === 'fleet' && html`<${Fleet} s=${s} />`}
      ${leftTool === 'artifacts' && html`<${Artifacts} s=${s} />`}
    </div>`)}

    ${folded && html`<div class="d-folded-grow" />`}

    <div class="d-subnav" role="group" aria-label="Workspace tools">
      <button type="button" title="Live Logs  ⌥6" class=${s.bottom === 'logs' ? 'active' : ''}
        aria-pressed=${s.bottom === 'logs'} onClick=${() => toggle('bottom', 'logs')}>
        <${Icon} n="logs" s=${14} /><span>Logs</span>
      </button>
      <button type="button" title="Command palette  ⌘K" onClick=${() => set({ palette: '' })}>
        <${Icon} n="search" s=${14} /><span>⌘K</span>
      </button>
    </div>

    <div class="d-foot">
      <button type="button" class="d-ws-folder" title="Project folder" onClick=${onOpenFolder}>
        <${Icon} n="folder" s=${15} />
        <span class="cut">${cwd || 'Choose project folder'}</span>
      </button>
      ${!folded && html`<div class="d-foot-meta">
        <${Version} s=${s} />
        <span class="grow" />
        ${s.auth?.enabled && s.auth.authenticated && html`<button type="button" class="d-foot-btn" title="Sign out" onClick=${logout}>
          <${Icon} n="logout" s=${13} /><span>Sign out</span>
        </button>`}
      </div>`}
      ${folded && s.auth?.enabled && s.auth.authenticated && html`<button type="button" class="d-icon d-foot-out" title="Sign out" aria-label="Sign out" onClick=${logout}>
        <${Icon} n="logout" s=${15} />
      </button>`}
    </div>
  </aside>`;
}

function compactElapsed(seconds) {
  if (seconds >= 86400) return `${Math.floor(seconds / 86400)}d ${Math.floor((seconds % 86400) / 3600)}h`;
  if (seconds >= 3600) return `${Math.floor(seconds / 3600)}h ${String(Math.floor((seconds % 3600) / 60)).padStart(2, '0')}m`;
  return clock(seconds);
}

function RunHeader({ s, onOpenFolder }) {
  const nowMs = useNow(s.snap?.status === 'running');
  const nowSec = nowMs ? Math.floor(nowMs / 1000) : nowSecs();
  const { ns, done, elapsed, live } = runMeta(s, nowSec);
  const allNs = nodes(s);
  const dr = draftCount();
  const stale = ns.filter((n) => n.status === 'stale').length;
  const rst = runStatus(s);
  const st = STATUS[rst] || STATUS.pending;
  const statusText = s.runId ? (s.snap?.status || 'loading') : 'draft';
  const special = specialViewNodes(allNs);
  const u = attention().length;
  const urg = urgent();
  const proposal = activePlannerProposal();
  const hasRunActions = dr > 0 || stale > 0 || special.compare.length > 0 || special.derby.length > 0 || (s.runId && live);

  return html`<header class="d-head">
    <div class="d-head-info">
      <div class="d-title">
        <${Title} s=${s} />
        <span class=${'d-label st-' + rst}><${Icon} n=${st.icon} s=${12} w=${2.2} />${statusText}</span>
      </div>
      <div class="d-meta">
        <span class="d-meta-item"><${Icon} n="steps" s=${14} />${s.runId ? `${done}/${ns.length} done` : `${allNs.length} ${allNs.length === 1 ? 'node' : 'nodes'}`}</span>
        ${s.runId && html`<b class="d-dot" /><span class="d-meta-item" title=${`${clock(elapsed)} elapsed`}><${Icon} n="clock" s=${13} />${compactElapsed(elapsed)}</span>`}
        ${s.runId && html`<span class=${'d-conn c-' + s.conn}>● ${s.conn}</span>`}
        <b class="d-dot" />
        <${RunConfigMenu} s=${s} onOpenFolder=${onOpenFolder} />
      </div>
    </div>
    <div class="d-head-actions">
      ${dr > 0 && html`<button type="button" class="btn go" aria-label=${s.runId ? `Run ${dr} new nodes` : `Run flow (${dr} nodes)`} title=${s.runId ? `Run ${dr} new nodes` : `Run flow (${dr} nodes)`} onClick=${() => runDrafts()}><${Icon} n="play" s=${12} /><span class="d-act-label">${s.runId ? `Run ${dr} new` : `Run flow (${dr})`}</span></button>`}
      ${!s.runId && dr > 0 && html`<button type="button" class="btn compact-icon" aria-label="Save canvas as pipeline" title="Save canvas as pipeline" onClick=${savePipeline}><${Icon} n="artifacts" s=${13} /><span class="d-act-label">Save</span></button>`}
      ${stale > 0 && html`<button type="button" class="btn compact-icon" aria-label=${`Rerun ${stale} stale nodes`} title=${`Rerun ${stale} stale nodes`} onClick=${rerunStale}><${Icon} n="refresh" s=${13} /><span class="d-act-label">Rerun stale (${stale})</span></button>`}
      ${special.compare.length > 0 && html`<button type="button" class="btn compact-icon" aria-label=${`Open Compare (${special.compare[0].id})`} title=${`Open Compare (${special.compare[0].id})`} onClick=${() => openAnalysis(special.compare[0].id)}><${Icon} n="compare" s=${13} /><span class="d-act-label">Compare</span></button>`}
      ${special.derby.length > 0 && html`<button type="button" class="btn compact-icon" aria-label=${`Open Derby (${special.derby[0].id})`} title=${`Open Derby (${special.derby[0].id})`} onClick=${() => openDerby(special.derby[0].id)}><${Icon} n="derby" s=${13} /><span class="d-act-label">Derby</span></button>`}
      ${s.runId && live && html`<button type="button" class="btn stop" aria-label="Stop the entire run" title="Stop the entire run — kills in-flight agents, pending nodes settle stopped" onClick=${() => stopRun()}><${Icon} n="stop" s=${12} /><span class="d-act-label">Stop run</span></button>`}
      ${hasRunActions && html`<span class="d-head-sep" aria-hidden="true" />`}
      <div class="d-head-drawers" role="group" aria-label="Right panels">
        <button type="button" title="Planner (supermodel)" data-panel-toggle="planner"
          class=${'d-drawer-btn d-drawer-planner' + (s.right === 'planner' ? ' active' : '') + (proposal ? ' has-proposal' : '')}
          aria-pressed=${s.right === 'planner'}
          onClick=${() => toggle('right', 'planner')}>
          <${Icon} n="planner" s=${15} /><span>Planner</span>
          ${proposal && html`<i class="d-nav-dot" title=${`Proposal ${proposalStatus(proposal)}`} />`}
        </button>
        <button type="button" title="Attention inbox  ⌥9" data-panel-toggle="inbox"
          class=${'d-drawer-btn d-drawer-inbox' + (s.right === 'inbox' ? ' active' : '') + (urg > 0 ? ' hot' : '')}
          aria-pressed=${s.right === 'inbox'}
          onClick=${() => toggle('right', 'inbox')}>
          <${Icon} n="tray" s=${15} /><span>Inbox</span>
          ${u > 0 && html`<b class=${'d-nav-badge' + (urg > 0 ? ' hot' : '')}>${u}</b>`}
        </button>
      </div>
    </div>
  </header>`;
}

function NodeListView({ s }) {
  const ns = nodes(s);
  const nowMs = useNow(s.snap?.status === 'running');
  const nowSec = nowMs ? Math.floor(nowMs / 1000) : nowSecs();
  if (!ns.length) {
    return html`<div class="d-list-empty">
      <div class="ce-t">No nodes in this ${s.runId ? 'run' : 'draft'}</div>
      <div>Add a model from <b>Fleet</b> or ask the <b>Planner</b> to draft a flow.</div>
      <div class="ce-b">
        <button type="button" class="btn" onClick=${() => set({ left: 'fleet', railCollapsed: false })}><${Icon} n="fleet" s=${13} /> Open Fleet</button>
        <button type="button" class="btn" onClick=${showPlanner}><${Icon} n="planner" s=${13} /> Ask the Planner</button>
      </div>
    </div>`;
  }
  return html`<div class="d-list" role="list" aria-label="Run nodes">
    ${ns.map((n) => {
      const st = STATUS[n.status] || STATUS.pending;
      const rawMode = n.permission_mode ?? n.task?.permission_mode ?? 'bypass';
      const compactMode = rawMode === 'accept-edits' ? 'edits' : rawMode || 'bypass';
      const selected = s.sel.includes(n.id);
      const turns = n.turns?.length ?? n.turns_count ?? 0;
      const live = n.status === 'running';
      const events = n.progress?.activity_events;
      const bytes = live ? (n.progress?.bytes ?? 0) : (n.output_len ?? n.output?.length ?? n.progress?.bytes ?? 0);
      const openQ = (n.questions || []).find((q) => !q.closed && q.answer == null);
      const failover = n.status === 'waiting' ? openFailoverForNode(s.snap, n.id) : null;
      const failoverCls = failover ? failureClassLabel(failover.failure?.class) : '';
      const pendingBlockers = n.status === 'pending' ? pendingFailoverBlockers(n.id, ns, s.snap) : [];
      const pendingReason = pendingBlockers.length ? formatPendingFailoverLabel(pendingBlockers, true) : '';
      const failedDiag = n.status === 'failed' && (failoverVerdictLabel(n.metrics?.verdict) || failureClassLabel(n.metrics?.last_failure?.class));
      const act = failover ? (failoverCls || 'Waiting for failover')
        : pendingReason ? pendingReason
        : failedDiag ? `${failedDiag}${n.metrics?.last_failure?.summary ? ' · ' + n.metrics.last_failure.summary.split('\n')[0] : ''}`
        : activityOf(n);
      const view = n.task?.view;
      const fullModel = n.model || 'default model';
      const onRowClick = (e) => {
        if (e.shiftKey || e.metaKey) select(n.id, true);
        else focusNode(n.id);
      };
      return html`<div key=${n.id} role="listitem" class=${'d-list-item st-' + n.status + (failover ? ' has-failover' : '') + (selected ? ' current' : '')}>
        <button type="button" class="d-list-main" aria-pressed=${selected} onClick=${onRowClick}>
          <div class="d-list-top">
            <i class=${'dot st-' + n.status} />
            <b class="cut" title=${n.id}>${n.id}</b>
            <span class="badge"><${Icon} n=${failover ? 'branch' : st.icon} s=${11} w=${2.2} /><span>${failover ? 'Waiting for failover' : st.label}</span></span>
            ${failoverCls && html`<span class="fo-class-tag">${failoverCls}</span>`}
            ${openQ && !failover && html`<span class="d-list-ask" title=${openQ.text} aria-label="Open question">?</span>`}
            <span class="d-list-agent cut" title=${`${n.harness || 'no harness'} / ${fullModel}`}>
              <span class=${'hz hz-' + (n.harness || '')}>${n.harness || 'no harness'}</span>
              <span class="cut" title=${fullModel}>${compactModelName(n.model)}</span>
            </span>
            ${n.task?.husky && html`<span class="chip card-husky" title=${`Husky: ${n.task.husky}`}><span>${n.task.husky}</span></span>`}
            ${n.iteration != null && html`<span class="card-ver" title=${`Iteration v${n.iteration}`}>v${n.iteration}</span>`}
            ${n.review_verdict && html`<span class=${'card-verdict v-' + n.review_verdict.verdict} title=${n.review_verdict.summary || n.review_verdict.verdict}>${{ approved: '✓ approved', changes_requested: '↻ changes', blocked: '⊘ blocked' }[n.review_verdict.verdict] || n.review_verdict.verdict}</span>`}
            ${n.optional && html`<span class="card-opt" title="Optional branch">opt</span>`}
            <span class="d-list-metrics">
              <span title="Elapsed time"><${Icon} n="clock" s=${12} /> ${dur(runSecs(n, nowSec))}</span>
              <span title="Transcript turns"><${Icon} n="logs" s=${12} /> ${turns}</span>
              ${live && events != null
                ? html`<span title="Session activity"><${Icon} n="timebar" s=${12} /> ${events}</span>`
                : html`<span title="Output size"><${Icon} n="artifacts" s=${12} /> ${size(bytes)}</span>`}
              ${(n.nudges || []).length > 0 && html`<span class="nud" title="Watchdog interventions"><${Icon} n="bell" s=${12} /> ${n.nudges.length}</span>`}
            </span>
          </div>
          <div class="d-list-sub">
            <span class="cut" title=${act}>${act}</span>
            ${(n.depends_on || []).length > 0 && html`<small class="cut">depends on: ${n.depends_on.join(', ')}</small>`}
          </div>
        </button>
        <div class="d-list-acts">
          <button type="button" class="card-mode" title=${`Settings · ${rawMode || 'bypass'}`} aria-label=${`Settings for ${n.id} · ${rawMode || 'bypass'}`} onClick=${() => focusNode(n.id, 'Brief')}>
            <${Icon} n=${rawMode === 'plan' ? 'shield' : 'sliders'} s=${11} /><span>${compactMode}</span>
          </button>
          ${view === 'compare' && !n.draft && html`<button type="button" class="d-icon sm" title="Open analysis" onClick=${() => openAnalysis(n.id)}><${Icon} n="compare" s=${13} /></button>`}
          ${view === 'derby' && !n.draft && html`<button type="button" class="d-icon sm" title="Open derby" onClick=${() => openDerby(n.id)}><${Icon} n="derby" s=${13} /></button>`}
          ${!n.draft && liveNode(n.status) && html`<button type="button" class="d-icon sm stop" title="Stop this node" onClick=${() => stopRun(n.id)}><${Icon} n="stop" s=${13} /></button>`}
          ${failover && html`<button type="button" class="btn fo-list-btn" onClick=${() => focusNode(n.id, 'Transcript')}>Review failover</button>`}
          ${n.status === 'failed' && html`<button type="button" class="btn" onClick=${() => rerun(n.id)}><${Icon} n="refresh" s=${12} /> Retry</button>`}
        </div>
      </div>`;
    })}
  </div>`;
}

function CenterStage({ s }) {
  const stageRef = useRef();
  const openQuickAdd = () => {
    const r = stageRef.current?.getBoundingClientRect();
    const cx = r ? Math.round(r.left + r.width / 2) : 480;
    const cy = r ? Math.round(r.top + Math.min(180, r.height / 3)) : 220;
    let x = 80, y = 80;
    if (canvasApi.el && canvasApi.el.isConnected) {
      const cr = canvasApi.el.getBoundingClientRect();
      const w = toWorld(cr.left + cr.width / 2, cr.top + cr.height / 2);
      x = Math.round(w.x - W / 2);
      y = Math.round(w.y - H / 2);
    }
    set({ quick: { x, y, cx, cy, from: !isCrew(s) && s.sel.length === 1 ? s.sel[0] : null } });
  };
  return html`<div class="stage" ref=${stageRef}>
    <div class="d-tools">
      ${isCrew(s) ? html`<button class="btn" onClick=${openQuickAdd}><${Icon} n="plus" /> Add member</button>` : html`<div class="d-switcher" role="group" aria-label="Workspace view">
        ${[['graph', 'Graph', 'steps'], ['list', 'List', 'list'], ['timeline', 'Timeline', 'timebar']].map(([id, label, ic]) => html`
          <button type="button" aria-pressed=${s.centerView === id} onClick=${() => setCenterView(id)}>
            <${Icon} n=${ic} s=${15} /><span>${label}</span>
          </button>`)}
      </div>`}
      <div class="d-tool-actions">
        ${!isCrew(s) && html`<button type="button" class="d-icon" title="Add node" aria-label="Add node" onClick=${openQuickAdd}>
          <${Icon} n="plus" s=${16} />
        </button>`}
        ${s.centerView === 'graph' && html`<button type="button" class="d-icon" title="Fit graph (F)" aria-label="Fit graph" onClick=${fitView}>
          <${Icon} n="fit" s=${15} />
        </button>`}
        <button type="button" class=${'d-icon' + (s.focusCanvas ? ' on' : '')}
          title=${s.focusCanvas ? 'Restore panels (Esc)' : 'Focus canvas'}
          aria-label=${s.focusCanvas ? 'Restore panels' : 'Focus canvas'}
          aria-pressed=${s.focusCanvas}
          onClick=${() => setFocusCanvas(!s.focusCanvas)}>
          <${Icon} n=${s.focusCanvas ? 'pane' : 'expand'} s=${16} />
        </button>
      </div>
    </div>
    ${s.centerView === 'graph' && html`<${Canvas} s=${s} />`}
    ${s.centerView === 'list' && html`<${NodeListView} s=${s} />`}
    ${s.centerView === 'timeline' && html`<div class="d-timeline-stage"><${Timeline} s=${s} onSelectNode=${(id) => focusNode(id)} /></div>`}
  </div>`;
}

function DragGhost({ d, k }) {
  if (!d) return null;
  const style = d.over ? { left: d.cx - (W / 2) * k, top: d.cy - (H / 2) * k, width: W * k, height: H * k } : { left: d.cx + 10, top: d.cy - 14 };
  return html`<div class=${'ghost' + (d.over ? ' card-like' : '')} style=${style}>
    <div class="g-in" style=${d.over ? { transform: `scale(${k})`, width: W, height: H } : null}>
      <b>${d.harness}</b><span class="cut">${compactModelName(d.model)}</span>${d.over && html`<div class="g-lines"><i /><i /><i /></div>`}</div></div>`;
}

function Picker({ title, items, onPick, onClose, style, cls = '' }) {
  const [q, setQ] = useState(''), [i, setI] = useState(0);
  const inp = useRef();
  useEffect(() => inp.current?.focus(), []);
  const list = items.filter((it) => it.label.toLowerCase().includes(q.toLowerCase())).slice(0, 16);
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

function Palette({ s, folded }) {
  const ns = nodes();
  const special = specialViewNodes(ns);
  const items = [
    { label: 'New Crew', icon: 'fleet', run: newCrew },
    { label: 'New Pipeline', icon: 'plus', run: () => { newCanvas(); setCenterView('graph'); } },
    ...(isCrew(s) ? [
      { label: 'Team Chat', icon: 'message', run: () => showCrewChat() },
      ...(s.runId ? [{ label: 'Save as team template…', icon: 'teams', run: () => saveTeamTemplate() }] : []),
    ] : [
      { label: `Run new nodes (${draftCount()})`, icon: 'play', run: () => runDrafts() },
      { label: 'Save canvas as pipeline', icon: 'artifacts', run: savePipeline },
      { label: 'Rerun stale', icon: 'refresh', run: rerunStale },
      { label: 'View: Graph', icon: 'steps', run: () => setCenterView('graph') },
      { label: 'View: List', icon: 'list', run: () => setCenterView('list') },
      { label: 'View: Timeline', icon: 'timebar', run: () => setCenterView('timeline') },
    ]),
    { label: s.focusCanvas ? 'Restore workspace panels' : 'Focus canvas', icon: 'expand', run: () => setFocusCanvas(!S.focusCanvas) },
    { label: folded ? 'Show sidebar' : 'Collapse sidebar', icon: 'pane', run: () => toggleRail(!folded) },
    { label: 'Fit graph to view', icon: 'fit', hint: 'F', run: fitView },
    { label: 'Undo', icon: 'undo', hint: '⌘Z', run: undoLast },
    ...special.compare.map((n) => ({ label: `Open Compare: ${n.id}`, icon: 'compare', run: () => openAnalysis(n.id) })),
    ...special.derby.map((n) => ({ label: `Open Derby: ${n.id}`, icon: 'derby', run: () => openDerby(n.id) })),
    ...(s.auth?.enabled && s.auth.authenticated ? [{ label: 'Sign out', icon: 'logout', run: logout }] : []),
    ...ALL.filter(t => !isCrew(s) || !['planner','timeline'].includes(t.id)).map((t) => ({
      label: `Toggle ${t.title}`,
      icon: t.id,
      hint: t.k ? `⌥${t.k}` : undefined,
      run: () => (t.side === 'left' ? openLeftSection(t.id)
        : t.id === 'timeline' ? setCenterView(S.centerView === 'timeline' ? 'graph' : 'timeline')
        : toggle(t.side, t.id)),
    })),
    ...ns.map((n) => ({ label: `Go to node: ${n.id}`, icon: 'node', run: () => focusNode(n.id) })),
    ...filterRuns(s.runs).slice(0, 20).map((r) => ({ label: `Open run: ${r.flow_name} (${crewBadge(r) || r.status})`, icon: 'runs', run: () => openRun(r.run_id) })),
    ...fleetItems().map((f) => ({ ...f, label: `Add node: ${f.label}`, run: () => addCentered(f.h, f.m) })),
  ];
  return html`<div class="scrim" onPointerDown=${() => set({ palette: null })}><${Picker} cls="palette" title="Type a command, node, run or model…" items=${items}
    onPick=${(it) => { set({ palette: null }); it.run(); }} onClose=${() => set({ palette: null })} /></div>`;
}

function QuickAdd({ q }) {
  return html`<div class="scrim clear" onPointerDown=${() => set({ quick: null })}><${Picker} cls="quick" title=${isCrew() ? "Add member…" : q.from ? `new node fed by ${q.from}…` : 'add node: harness or model…'}
    items=${isCrew() ? memberChoices(S) : fleetItems()} style=${{ left: Math.max(16, Math.min(q.cx, innerWidth - 300)), top: Math.max(16, Math.min(q.cy, innerHeight - 360)) }}
    onPick=${(f) => {
      set({ quick: null });
      const spec = isCrew() ? f.data : { harness: f.h, model: f.m, from: q.from };
      addNode({ ...spec, x: Math.round(q.x / 10) * 10, y: Math.round(q.y / 10) * 10 });
    }}
    onClose=${() => set({ quick: null })} /></div>`;
}

let lastDesktopFocus = null;
document.addEventListener('focusin', (e) => {
  if (e.target instanceof HTMLElement) lastDesktopFocus = e.target;
}, true);

const PHONE_PARTS = { Title, FolderPicker, Analysis, Derby };
function App() {
  const s = useStore();
  const viewportWidth = useViewportWidth();
  const plannerComposer = usePlannerComposer();
  const [bootPickerOpen, setBootPickerOpen] = useState(false);
  const [folderPickerOpen, setFolderPickerOpen] = useState(false);
  const inspectorRef = useRef();
  const inspectorRestoreRef = useRef(null);
  const inspectorWasOverlayRef = useRef(false);

  useEffect(() => {
    const u = urgent();
    const name = s.snap?.flow_name || s.flow.name;
    document.title = u ? `(${u}) zori · ${name}` : `zori · ${name}`;
  });
  useEffect(() => {
    if (s.settings && s.settings.default_cwd == null && !s.settingsLoading) setBootPickerOpen(true);
  }, [s.settings?.default_cwd]);

  useEffect(() => {
    const overlayOpen = authGateState(s.auth) === 'ready' && !s.narrow && !s.focusCanvas && !!s.right
      && desktopLayoutMode({
        width: viewportWidth,
        railCollapsed: s.railCollapsed,
        hasInspector: true,
        focusCanvas: s.focusCanvas,
        railWidth: s.size.rail,
        inspectorWidth: s.size.right,
      }).inspectorOverlay;
    if (overlayOpen && !inspectorWasOverlayRef.current) {
      const active = document.activeElement instanceof HTMLElement && document.activeElement !== document.body
        ? document.activeElement
        : lastDesktopFocus;
      inspectorRestoreRef.current = { el: active || null, panel: s.right };
    }
    if (overlayOpen) {
      const panel = inspectorRef.current;
      if (panel && !panel.contains(document.activeElement)) {
        const target = panel.querySelector('button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])') || panel;
        target.focus({ preventScroll: true });
      }
    } else if (inspectorWasOverlayRef.current) {
      const restore = inspectorRestoreRef.current;
      inspectorRestoreRef.current = null;
      const fallback = restore?.panel ? document.querySelector(`[data-panel-toggle="${restore.panel}"]`) : null;
      const target = fallback || (restore?.el?.isConnected && !restore.el.closest('.d-inspector') ? restore.el : null);
      if (target?.isConnected) requestAnimationFrame(() => target.focus({ preventScroll: true }));
    }
    inspectorWasOverlayRef.current = overlayOpen;
  }, [s.auth, s.narrow, s.focusCanvas, s.right, viewportWidth, s.railCollapsed, s.size.rail, s.size.right]);

  const gate = authGateState(s.auth);
  if (gate === 'checking') return html`<div class="auth-screen"><div class="z-brand-lockup checking"><span class="z-emblem" aria-hidden="true" /><strong class="z-word">zori</strong></div></div>`;
  if (gate === 'login') return html`<${Login} s=${s} />`;
  if (s.narrow) return html`<${Phone} s=${s} parts=${PHONE_PARTS} />`;

  const layout = desktopLayoutMode({
    width: viewportWidth,
    railCollapsed: s.railCollapsed,
    hasInspector: !!s.right,
    focusCanvas: s.focusCanvas,
    railWidth: s.size.rail,
    inspectorWidth: s.size.right,
  });
  const desktopStyle = {};
  if (s.size.rail > 0) desktopStyle['--rail'] = `${s.size.rail}px`;
  if (s.size.right > 0) desktopStyle['--inspector'] = `${s.size.right}px`;
  const RightPanel = s.right ? PANELS[s.right] : null;
  const inspectorOverlay = !s.focusCanvas && !!RightPanel && layout.inspectorOverlay;

  return html`<div class=${'app desktop' + (s.drag ? ' dragging' : '') + (layout.folded ? ' folded' : '') + (s.focusCanvas ? ' d-focus' : '')} style=${desktopStyle}>
    ${!s.focusCanvas && html`<${DesktopRail} s=${s} folded=${layout.folded} onOpenFolder=${() => setFolderPickerOpen(true)} inert=${inspectorOverlay} />`}
    <main class="d-main" inert=${inspectorOverlay}>
      ${isCrew(s) ? html`<${CrewHeader} key=${s.runId} s=${s} />` : html`<${RunHeader} s=${s} onOpenFolder=${() => setFolderPickerOpen(true)} />`}
      <div class="center">
        <${CenterStage} s=${s} />
        ${!s.focusCanvas && s.bottom && html`<${BottomPanel} s=${s} />`}
      </div>
    </main>
    ${!s.focusCanvas && RightPanel && html`
      ${layout.inspectorOverlay && html`<div class="d-inspector-scrim" onPointerDown=${() => set({ right: null })} />`}
      <aside ref=${inspectorRef} tabIndex="-1"
        role=${layout.inspectorOverlay ? 'dialog' : undefined}
        aria-modal=${layout.inspectorOverlay ? 'true' : undefined}
        aria-label=${s.right === 'crew-chat' ? 'Team Chat' : `${TOOLS.right.find(([id]) => id === s.right)?.[1] || 'Inspector'} panel`}
        class=${'panel p-right d-inspector' + (layout.inspectorOverlay ? ' is-overlay' : '')} key=${s.right}>
        <${Resizer} side="right" />
        <${RightPanel} key=${s.runId && isCrew(s) ? s.runId : undefined} s=${s} composer=${plannerComposer} />
      </aside>`}
    ${s.derby && html`<${Derby} key=${s.derby.node} s=${s} />`}
    ${s.analysis && html`<${Analysis} key=${s.analysis.node} s=${s} />`}
    <${DragGhost} d=${s.drag} k=${s.view.k} />
    ${s.palette != null && html`<${Palette} s=${s} folded=${layout.folded} />`}
    ${s.crewMember && html`<div class="d-inspector crew-modal"><${MemberDrawer} task=${s.crewMember} /></div>`}
    ${s.quick && html`<${QuickAdd} q=${s.quick} />`}
    ${s.toast && html`<div class=${'toast t-' + s.toast.kind} key=${s.toast.at}>${s.toast.text}</div>`}
    ${folderPickerOpen && html`<${FolderPicker} cwd=${s.settings?.default_cwd} onSave=${(v) => saveSettings(v)} onClose=${() => setFolderPickerOpen(false)} />`}
    ${bootPickerOpen && html`<${FolderPicker} cwd=${''} onSave=${(v) => saveSettings(v).then(() => setBootPickerOpen(false))} onClose=${null} />`}
  </div>`;
}

function inspectorOverlayActive() {
  if (S.narrow || S.focusCanvas || !S.right || typeof innerWidth !== 'number') return false;
  return desktopLayoutMode({
    width: innerWidth,
    railCollapsed: S.railCollapsed,
    hasInspector: true,
    focusCanvas: S.focusCanvas,
    railWidth: S.size.rail,
    inspectorWidth: S.size.right,
  }).inspectorOverlay;
}

addEventListener('keydown', (e) => {
  if (authGateState(S.auth) !== 'ready') return;
  // Native modal dialogs (zymi, sheets, harness pickers) own their keyboard
  // interaction. Escape and shortcuts must not leak through the backdrop into
  // canvas selection or workspace navigation.
  if (document.querySelector('dialog[open]')) return;
  if (S.analysis && (!S.narrow || phoneTop(S.m)?.v === 'analysis')) {
    if (e.key === 'Escape') { e.preventDefault(); S.narrow ? phoneBack() : closeAnalysis(); }
    return;
  }
  if (S.derby && (!S.narrow || phoneTop(S.m)?.v === 'derby')) {
    if (e.key === 'Escape') { e.preventDefault(); S.narrow ? phoneBack() : closeDerby(); }
    return;
  }
  const typing = /INPUT|TEXTAREA|SELECT/.test(document.activeElement?.tagName);
  const overlayInspector = inspectorOverlayActive();
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
    e.preventDefault();
    if (!overlayInspector) return set({ palette: S.palette == null ? '' : null });
    return;
  }
  if (e.key === 'Escape') {
    if (S.palette != null || S.quick || S.inbox) return set({ palette: null, quick: null, inbox: false });
    if (overlayInspector) {
      e.preventDefault();
      return set({ right: null });
    }
    if (!typing && S.focusCanvas) return setFocusCanvas(false);
    return set({ palette: null, quick: null, inbox: false, ...(typing ? {} : { sel: [], selEdge: null, nodeTabRequest: null }) });
  }
  if (e.altKey && /^Digit[1-9]$/.test(e.code)) {
    const t = ALL.find((x) => x.k === +e.code.slice(5));
    if (!t) return;
    e.preventDefault();
    if (overlayInspector && t.side !== 'right') return;
    if (isCrew() && t.id === 'planner') return showCrewChat();
    if (t.side === 'left') return openLeftSection(t.id);
    if (isCrew() && t.id === 'timeline') return;
    if (t.id === 'timeline') return setCenterView(S.centerView === 'timeline' ? 'graph' : 'timeline');
    return toggle(t.side, t.id);
  }
  if (typing) return;
  if (overlayInspector) return;
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); return undoLast(); }
  if (e.key === 'Backspace' || e.key === 'Delete') return removeSelected();
  if (S.centerView === 'graph' && (e.key === 'f' || e.key === 'F')) return fitView();
  if (S.centerView === 'graph' && (e.key === '+' || e.key === '=')) return zoomBy(1.2);
  if (S.centerView === 'graph' && e.key === '-') return zoomBy(1 / 1.2);
});

try {
  const sz = JSON.parse(localStorage.getItem(SIZE_STORAGE_KEY) || 'null');
  if (sz && typeof sz === 'object') {
    S.size = {
      ...S.size,
      rail: typeof sz.rail === 'number' && sz.rail >= 0 ? sz.rail : 0,
      bottom: typeof sz.bottom === 'number' && sz.bottom >= 160 ? sz.bottom : S.size.bottom,
      right: typeof sz.right === 'number' && sz.right >= 0 ? sz.right : 0,
    };
    if (sz.left != null) S.left = normalizeLeftSection(sz.left);
  }
} catch { /* default sizes */ }
initPhoneMode();
render(html`<${App} />`, document.getElementById('app'));
boot();
