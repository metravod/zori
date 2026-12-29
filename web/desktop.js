// Pure desktop workspace helpers: configuration derivation, responsive pane
// rules, node-tab resolution, and run filtering. Kept DOM-free so unit tests
// and downstream canvas/inspector work can share one authoritative contract.

export const CENTER_VIEWS = ['graph', 'list', 'timeline'];
export const LEFT_SECTIONS = ['teams', 'pipelines', 'research', 'fleet', 'artifacts'];
export const RUN_SECTIONS = ['team', 'pipeline', 'research'];
export const NODE_TABS = ['Transcript', 'Brief', 'Artifacts'];

// Migrate legacy `left: 'runs'` persisted state to `'pipelines'` and clamp any
// unknown value to the default section.
export function normalizeLeftSection(left) {
  if (left === 'runs') return 'pipelines';
  return LEFT_SECTIONS.includes(left) ? left : 'pipelines';
}

// Authoritative backend `section` wins; fallback handles pre-merge servers or
// legacy fixtures that omit `section`.
export function runSection(run) {
  if (!run || typeof run !== 'object') return 'pipeline';
  if (RUN_SECTIONS.includes(run.section)) return run.section;
  if (run.kind === 'crew') return 'team';
  if (run.origin?.kind === 'judge' || String(run.flow_name || '').startsWith('run-derby:')) return 'research';
  return 'pipeline';
}

// Filter non-chat runs to one section (`team` | `pipeline` | `research`) plus
// optional case-insensitive search.
export function filterRunsBySection(runs, section, query = '') {
  const base = filterRuns(runs, query);
  if (!RUN_SECTIONS.includes(section)) return base;
  return base.filter((r) => runSection(r) === section);
}

// Top-level YAML mode from `/api/flows`: `'crew' | 'pipeline' | 'experiment' | null`.
// Absent `mode` falls back to `'pipeline'`; explicit `null` means unparseable YAML.
export function flowMode(flow) {
  if (!flow || typeof flow !== 'object') return 'pipeline';
  return flow.mode === undefined ? 'pipeline' : flow.mode;
}

// Filter `/api/flows` templates for the Teams or Pipelines rail section.
export function filterFlowsForSection(flows, section) {
  const list = Array.isArray(flows) ? flows : [];
  if (section === 'teams' || section === 'team') {
    return list.filter((f) => flowMode(f) === 'crew');
  }
  if (section === 'pipelines' || section === 'pipeline') {
    return list.filter((f) => {
      const m = flowMode(f);
      return m !== 'crew' && m !== 'experiment';
    });
  }
  return [];
}
export const DESKTOP_RAIL_RANGE = [200, 420];
export const DESKTOP_INSPECTOR_RANGE = [340, 720];
export const DESKTOP_AUTO_FOLD_WIDTH = 1130;
export const DESKTOP_MIN_STAGE_WIDTH = 380;

export function clampPaneWidth(px, range, viewportWidth = null) {
  const [min, max] = range;
  const ceiling = viewportWidth != null ? Math.max(min, Math.min(max, Math.floor(viewportWidth * 0.56))) : max;
  return Math.max(min, Math.min(ceiling, Math.round(px)));
}

// Compute effective desktop pane modes from viewport width, user rail fold
// preference, and whether an inspector panel is open. Never changes the
// <=768px phone threshold owned by web/phone.js.
export function desktopLayoutMode({
  width = 1364,
  railCollapsed = null,
  hasInspector = false,
  focusCanvas = false,
  railWidth = 0,
  inspectorWidth = 0,
} = {}) {
  if (focusCanvas) {
    return { folded: true, inspectorOverlay: false, hideChrome: true };
  }
  const autoFold = width < DESKTOP_AUTO_FOLD_WIDTH;
  const folded = railCollapsed == null ? autoFold : !!railCollapsed;
  const effRail = folded ? 68 : (railWidth || Math.max(222, Math.min(275, Math.round(width * 0.1765))));
  const effInspector = inspectorWidth || Math.max(385, Math.min(518, Math.round(width * 0.322)));
  const inspectorOverlay = hasInspector && (width - effRail - effInspector < DESKTOP_MIN_STAGE_WIDTH);
  return { folded, inspectorOverlay, hideChrome: false };
}

// Resolve which inspector tab should open for a node on desktop vs phone.
// Snapshot refreshes leave `request` unchanged, so manual tab picks persist.
export function resolveNodeTab({ phone = false, runId = null, node = null, request = null } = {}) {
  if (phone) return 'Transcript';
  if (!node) return 'Transcript';
  if (request && request.id === node.id && request.runId === runId) {
    if (request.tab === 'Brief') return 'Brief';
    if (NODE_TABS.includes(request.tab) && !node.draft) return request.tab;
  }
  return node.draft ? 'Brief' : 'Transcript';
}

// Extract real run configuration without inventing demo defaults. Every field
// distinguishes an explicitly configured value from an omitted server default.
export function runConfigSummary(s) {
  const flow = s?.flow || {};
  const snap = s?.snap || null;
  const isDraft = !s?.runId;
  const orch = (isDraft ? flow.orchestration : (snap?.orchestration ?? flow.orchestration)) || null;
  const mode = orch?.mode || 'manual';
  const flowMaxParallel = flow.max_parallel ?? null;
  const orchMaxParallel = orch?.max_parallel ?? null;
  let effectiveParallel = null;
  if (flowMaxParallel != null && orchMaxParallel != null) {
    effectiveParallel = Math.min(flowMaxParallel, orchMaxParallel);
  } else if (orchMaxParallel != null) {
    effectiveParallel = orchMaxParallel;
  } else if (flowMaxParallel != null) {
    effectiveParallel = flowMaxParallel;
  }
  const wd = flow.watchdog || null;
  const projectFolder = flow.cwd || s?.settings?.default_cwd || null;
  const projectFolderSource = flow.cwd ? 'flow' : (s?.settings?.default_cwd ? 'workspace' : null);

  return {
    isDraft,
    locked: !isDraft,
    name: snap?.flow_name || flow.name || s?.runId || 'new-flow',
    projectFolder,
    projectFolderSource,
    orchestration: {
      mode,
      maxNodes: orch?.max_nodes ?? null,
      maxDepth: orch?.max_depth ?? null,
      maxReviewRounds: orch?.max_review_rounds ?? null,
      maxParallel: orchMaxParallel,
      timeoutMinutes: orch?.timeout_minutes ?? null,
      allowedHuskies: Array.isArray(orch?.allowed_huskies) ? orch.allowed_huskies : [],
    },
    flowMaxParallel,
    effectiveParallel,
    permissionMode: flow.permission_mode ?? null,
    defaultTimeoutSecs: flow.default_timeout_secs ?? null,
    failover: flow.failover ? {
      mode: flow.failover.mode || 'ask',
      to: Array.isArray(flow.failover.to) ? flow.failover.to : [],
      maxHandoffs: flow.failover.max_handoffs ?? 2,
    } : null,
    watchdog: wd ? {
      nudges: wd.nudges ?? null,
      retry: wd.retry ?? null,
      ask: wd.ask ?? null,
      unattended: wd.unattended ?? null,
      extendOnProgress: wd.extend_on_progress ?? null,
      askTimeoutSecs: wd.ask_timeout_secs ?? null,
    } : null,
  };
}

// Case-insensitive run history search excluding planner chat runs.
export function filterRuns(runs, query = '') {
  const needle = String(query || '').trim().toLowerCase();
  return (runs || []).filter((r) => {
    if (!r || r.kind === 'chat' || r.chat_title) return false;
    if (!needle) return true;
    const hay = `${r.flow_name || ''} ${r.run_id || ''} ${r.status || ''}`.toLowerCase();
    return hay.includes(needle);
  });
}

// Find non-draft Compare / Derby view nodes in the active run for direct access.
export function specialViewNodes(ns) {
  const list = Array.isArray(ns) ? ns : [];
  return {
    compare: list.filter((n) => !n.draft && n.task?.view === 'compare'),
    derby: list.filter((n) => !n.draft && n.task?.view === 'derby'),
  };
}

export function crewBadge(run) {
  return run.kind === 'crew' ? 'CREW · ' + (run.crew_paused ? 'paused' : (run.crew_active || 0) + ' working') : '';
}
