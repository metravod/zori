import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import {
  CENTER_VIEWS, DESKTOP_RAIL_RANGE, DESKTOP_INSPECTOR_RANGE,
  clampPaneWidth, desktopLayoutMode, resolveNodeTab,
  runConfigSummary, filterRuns, specialViewNodes,
} from './desktop.js';
import {
  S, set, select, focusNode, toggle, setCenterView, setFocusCanvas,
  toggleRail, showPlanner, newCanvas,
} from './store.js';

test('desktop shell • runConfigSummary reflects real config without demo defaults', () => {
  const empty = runConfigSummary({ runId: null, flow: { name: 'draft-1', tasks: [] }, snap: null, settings: {} });
  assert.equal(empty.isDraft, true);
  assert.equal(empty.locked, false);
  assert.equal(empty.projectFolder, null);
  assert.equal(empty.orchestration.mode, 'manual');
  assert.equal(empty.effectiveParallel, null);
  assert.equal(empty.permissionMode, null);
  assert.equal(empty.watchdog, null);

  const started = runConfigSummary({
    runId: 'run-42',
    settings: { default_cwd: '/workspace/default' },
    flow: {
      name: 'release-check',
      cwd: '/workspace/project',
      max_parallel: 4,
      permission_mode: 'accept-edits',
      default_timeout_secs: 900,
      watchdog: { nudges: 2, retry: 0, ask: true, unattended: false },
      orchestration: { mode: 'manual', max_nodes: 8 },
    },
    snap: {
      flow_name: 'release-check',
      orchestration: { mode: 'assisted', max_nodes: 10, max_depth: 3, max_review_rounds: 2, max_parallel: 2, allowed_huskies: ['reviewer'] },
    },
  });
  assert.equal(started.isDraft, false);
  assert.equal(started.locked, true);
  assert.equal(started.projectFolder, '/workspace/project');
  assert.equal(started.projectFolderSource, 'flow');
  assert.equal(started.orchestration.mode, 'assisted');
  assert.equal(started.orchestration.maxNodes, 10);
  assert.equal(started.orchestration.maxDepth, 3);
  assert.equal(started.orchestration.maxReviewRounds, 2);
  assert.deepEqual(started.orchestration.allowedHuskies, ['reviewer']);
  assert.equal(started.effectiveParallel, 2);
  assert.equal(started.permissionMode, 'accept-edits');
  assert.equal(started.defaultTimeoutSecs, 900);
  assert.deepEqual(started.watchdog, {
    nudges: 2, retry: 0, ask: true, unattended: false, extendOnProgress: null, askTimeoutSecs: null,
  });
});

test('desktop shell • responsive layout folds rail then overlays inspector on narrow viewports', () => {
  assert.deepEqual(desktopLayoutMode({ width: 1920, hasInspector: true }), { folded: false, inspectorOverlay: false, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 1364, hasInspector: true }), { folded: false, inspectorOverlay: false, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 1280, hasInspector: true }), { folded: false, inspectorOverlay: false, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 1024, hasInspector: true }), { folded: true, inspectorOverlay: false, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 820, hasInspector: true }), { folded: true, inspectorOverlay: true, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 769, hasInspector: true }), { folded: true, inspectorOverlay: true, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 769, hasInspector: false }), { folded: true, inspectorOverlay: false, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 1024, railCollapsed: false, hasInspector: true }), { folded: false, inspectorOverlay: false, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 1364, railCollapsed: true, hasInspector: true }), { folded: true, inspectorOverlay: false, hideChrome: false });
  assert.deepEqual(desktopLayoutMode({ width: 1364, focusCanvas: true, hasInspector: true }), { folded: true, inspectorOverlay: false, hideChrome: true });

  assert.equal(clampPaneWidth(120, DESKTOP_RAIL_RANGE, 1364), 200);
  assert.equal(clampPaneWidth(500, DESKTOP_RAIL_RANGE, 1364), 420);
  assert.equal(clampPaneWidth(600, DESKTOP_INSPECTOR_RANGE, 900), 504);
});

test('desktop shell • resolveNodeTab contract separates desktop requests, drafts and phone', () => {
  const doneNode = { id: 'a', draft: false };
  const draftNode = { id: 'd', draft: true };

  assert.equal(resolveNodeTab({ phone: false, runId: 'r1', node: doneNode, request: null }), 'Transcript');
  assert.equal(resolveNodeTab({ phone: false, runId: 'r1', node: draftNode, request: null }), 'Brief');
  assert.equal(resolveNodeTab({ phone: false, runId: 'r1', node: doneNode, request: { runId: 'r1', id: 'a', tab: 'Brief' } }), 'Brief');
  assert.equal(resolveNodeTab({ phone: false, runId: 'r1', node: doneNode, request: { runId: 'r1', id: 'a', tab: 'Artifacts' } }), 'Artifacts');
  assert.equal(resolveNodeTab({ phone: false, runId: 'r2', node: doneNode, request: { runId: 'r1', id: 'a', tab: 'Brief' } }), 'Transcript');
  assert.equal(resolveNodeTab({ phone: false, runId: 'r1', node: draftNode, request: { runId: 'r1', id: 'd', tab: 'Transcript' } }), 'Brief');
  assert.equal(resolveNodeTab({ phone: true, runId: 'r1', node: doneNode, request: { runId: 'r1', id: 'a', tab: 'Brief' } }), 'Transcript');
  assert.equal(resolveNodeTab({ phone: true, runId: 'r1', node: draftNode, request: { runId: 'r1', id: 'd', tab: 'Brief' } }), 'Transcript');
});

test('desktop shell • center views, focus mode, selection and newCanvas state transitions', () => {
  set({
    runId: 'run-1',
    snap: { nodes: { a: { id: 'a', status: 'done' }, b: { id: 'b', status: 'running' } } },
    flow: { name: 'f', tasks: [{ id: 'a' }, { id: 'b' }] },
    sel: [], right: null, left: 'runs', centerView: 'graph', focusCanvas: false, railCollapsed: null,
  });

  focusNode('a', 'Brief');
  assert.equal(S.right, 'node');
  assert.deepEqual(S.sel, ['a']);
  assert.deepEqual(S.nodeTabRequest, { runId: 'run-1', id: 'a', tab: 'Brief' });

  // Switching center view keeps the same run and selected node.
  for (const view of CENTER_VIEWS) {
    setCenterView(view);
    assert.equal(S.centerView, view);
    assert.deepEqual(S.sel, ['a']);
  }
  setCenterView('invalid-view');
  assert.equal(S.centerView, 'timeline');

  // Focus mode hides chrome; opening a node, planner, or panel exits focus mode.
  setFocusCanvas(true);
  assert.equal(S.focusCanvas, true);
  focusNode('b');
  assert.equal(S.focusCanvas, false);
  assert.equal(S.right, 'node');
  assert.equal(S.nodeTabRequest.tab, 'Transcript');

  setFocusCanvas(true);
  showPlanner();
  assert.equal(S.focusCanvas, false);
  assert.equal(S.right, 'planner');

  toggleRail(true);
  assert.equal(S.railCollapsed, true);
  toggle('left', 'fleet');
  assert.equal(S.left, 'fleet');
  assert.equal(S.railCollapsed, false);

  // New run opens an empty draft canvas and clears stale selection/tab request.
  newCanvas();
  assert.equal(S.runId, null);
  assert.equal(S.snap, null);
  assert.deepEqual(S.sel, []);
  assert.equal(S.nodeTabRequest, null);
  select(null);
  assert.equal(S.nodeTabRequest, null);
});

test('desktop shell • filterRuns and specialViewNodes filter real data cleanly', () => {
  const runs = [
    { run_id: 'r1', flow_name: 'Release Audit', status: 'running' },
    { run_id: 'chat-1', flow_name: 'planner', chat_title: 'Plan release', status: 'completed' },
    { run_id: 'r2', flow_name: 'Mobile Redesign', status: 'completed' },
  ];
  assert.deepEqual(filterRuns(runs, '').map((r) => r.run_id), ['r1', 'r2']);
  assert.deepEqual(filterRuns(runs, 'mobile').map((r) => r.run_id), ['r2']);
  assert.deepEqual(filterRuns(runs, 'r1').map((r) => r.run_id), ['r1']);
  assert.deepEqual(filterRuns(runs, 'running').map((r) => r.run_id), ['r1']);

  const views = specialViewNodes([
    { id: 'c1', draft: false, task: { view: 'compare' } },
    { id: 'c2', draft: true, task: { view: 'compare' } },
    { id: 'd1', draft: false, task: { view: 'derby' } },
    { id: 'n1', draft: false, task: {} },
  ]);
  assert.deepEqual(views.compare.map((n) => n.id), ['c1']);
  assert.deepEqual(views.derby.map((n) => n.id), ['d1']);
});

test('desktop shell • packaging, phone boundary, tokens and no demo code', () => {
  const router = readFileSync(new URL('../src/ui/router.rs', import.meta.url), 'utf8');
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  const desktop = readFileSync(new URL('./desktop.js', import.meta.url), 'utf8');
  const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
  const phone = readFileSync(new URL('./phone.js', import.meta.url), 'utf8');
  const canvas = readFileSync(new URL('./canvas.js', import.meta.url), 'utf8');

  assert.ok(router.includes('("desktop.js", include_str!("../../web/desktop.js"))'), 'desktop.js registered in WEB_FILES');
  assert.ok(phone.includes('(max-width: 768px)'), 'phone breakpoint preserved at 768px');
  assert.ok(css.includes('--rail: clamp(222px, 17.65vw, 275px);'), 'rail width token present');
  assert.ok(css.includes('--inspector: clamp(385px, 32.2vw, 518px);'), 'inspector width token present');
  assert.ok(app.includes('Math.floor(nowMs / 1000)'), 'live run header elapsed clock uses seconds');
  assert.ok(app.includes('Stop run') && app.includes('stopRun()'), 'header stop targets whole run');
  assert.ok(app.includes('Stop this node') && app.includes('stopRun(n.id)'), 'list view stop targets node');
  assert.ok(canvas.includes('Stop this node') && canvas.includes('stopRun(n.id)'), 'card stop targets node');
  assert.ok(css.includes('color-scheme: dark;'), 'desktop app sets dark color-scheme');
  assert.ok(css.includes('--surface-human: #29292f;'), 'desktop app defines --surface-human token');

  for (const [name, src] of [['app.js', app], ['desktop.js', desktop], ['canvas.js', canvas], ['styles.css', css]]) {
    assert.ok(!/globalThis\.demo|viewer\.js|whales2human|\bsimulate\s*\(/.test(src), `no demo artifact in ${name}`);
  }
});

test('desktop shell • Option A navigation splits left rail from RunHeader right drawers', () => {
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');

  const railStart = app.indexOf('function DesktopRail(');
  const headStart = app.indexOf('function RunHeader(');
  const listStart = app.indexOf('function NodeListView(');
  assert.ok(railStart > 0 && headStart > railStart && listStart > headStart);
  const railSrc = app.slice(railStart, headStart);
  const headSrc = app.slice(headStart, listStart);

  // Left rail contains only left-panel sections + Logs/⌘K and never drops active state on right drawer toggle.
  for (const label of ['>Runs<', '>Fleet<', '>Pipelines<', '>Artifacts<', '>Logs<', '>⌘K<']) {
    assert.ok(railSrc.includes(label), `DesktopRail includes ${label}`);
  }
  assert.ok(!railSrc.includes('>Planner<'), 'Planner moved out of DesktopRail');
  assert.ok(!railSrc.includes('>Inbox<'), 'Inbox moved out of DesktopRail');
  assert.ok(!railSrc.includes("s.right !== 'planner'"), 'Runs active state no longer resets on right panel');
  assert.ok(railSrc.includes("class=${leftTool === 'runs' ? 'active' : ''}"), 'Runs active state tracks leftTool only');

  // RunHeader hosts Planner (Polaris icon + proposal dot) and Inbox (badge + urgent state) in .d-head-drawers.
  assert.ok(headSrc.includes('class="d-head-sep"'), 'RunHeader separates run actions from drawer toggles');
  assert.ok(headSrc.includes('class="d-head-drawers"'), 'RunHeader groups right drawer toggles');
  assert.ok(headSrc.includes('<${Icon} n="planner"') && headSrc.includes('>Planner<') && headSrc.includes('d-nav-dot'), 'RunHeader has Planner toggle with Polaris icon and proposal indicator');
  assert.ok(headSrc.includes('<${Icon} n="tray"') && headSrc.includes('>Inbox<') && headSrc.includes('d-nav-badge'), 'RunHeader has Inbox toggle with attention badge');
  assert.ok(css.includes('.d-head-drawers') && css.includes('.d-drawer-btn') && css.includes('.d-head-sep'), 'header drawer styles defined');

  // Alt+1..9 and Cmd/Ctrl+K shortcuts remain intact.
  assert.ok(app.includes("['planner', 'Planner (supermodel)', 8]") && app.includes("['inbox', 'Attention inbox', 9]"));
  assert.ok(app.includes('/^Digit[1-9]$/') && app.includes("e.key.toLowerCase() === 'k'"));
});

test('desktop shell • New Pipeline and New Crew share equal primary style, icons and folded centering', () => {
  const app = readFileSync(new URL('./app.js', import.meta.url), 'utf8');
  const icons = readFileSync(new URL('./icons.js', import.meta.url), 'utf8');
  const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');

  const railStart = app.indexOf('function DesktopRail(');
  const headStart = app.indexOf('function RunHeader(');
  const railSrc = app.slice(railStart, headStart);

  assert.ok(icons.includes('pipelinePlus:'), 'icons.js defines pipelinePlus');
  assert.ok(icons.includes('usersPlus:'), 'icons.js defines usersPlus');
  assert.ok(railSrc.includes('<button type="button" class="d-primary d-create" title="New Pipeline" aria-label="New Pipeline"'), 'New Pipeline uses fixed primary create class');
  assert.ok(railSrc.includes('<button type="button" class="d-primary d-create" title="New Crew" aria-label="New Crew"'), 'New Crew uses fixed primary create class');
  assert.ok(railSrc.includes('<${Icon} n="pipelinePlus" s=${18} w=${2} /><span>Pipeline</span>'), 'New Pipeline uses 18px pipelinePlus icon');
  assert.ok(railSrc.includes('<${Icon} n="usersPlus" s=${18} w=${2} /><span>Crew</span>'), 'New Crew uses 18px usersPlus icon');
  assert.ok(!railSrc.includes("isCrew(s) ? 'd-create btn'"), 'New Pipeline no longer swaps to .btn');
  assert.ok(!railSrc.includes("isCrew(s) ? 'd-primary d-create'"), 'New Crew no longer swaps to .btn');

  assert.ok(css.includes('.crew-new { display: flex; align-items: center; gap: 8px; min-width: 0; margin: 2px 0 14px; flex: none; }'));
  assert.ok(css.includes('.d-rail.is-folded .crew-new { flex-direction: column; gap: 8px; }'));
  assert.ok(css.includes('.d-rail.is-folded .crew-new .d-create { flex: none; width: 100%; padding: 0; gap: 0; }'));
  assert.ok(!css.includes('.crew-new .d-create.btn'), 'obsolete .d-create.btn override removed');
});
