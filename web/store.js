// Console state and every action, against the zori API. The canvas shows one
// graph: the open run's nodes (live, from the SSE snapshot) plus client-side
// drafts. Drafts become real nodes on "Run": in a run via POST /patch, with no
// run open (compose mode) via POST /api/flows/boot.
import { useEffect, useReducer, useState } from './vendor/preact-htm.js';
import { applyHusky } from './husky.js';
import { layout, wouldCycle, uniqueId, serverTask, freeSpot, proposedTask, STEP_Y } from './graph.js';
import { CENTER_VIEWS } from './desktop.js';

const subs = new Set();
let crewLinkTimer = null;
const failoverInFlight = new Set();
const blankFlow = () => ({ name: 'new-flow', tasks: [] });
export let S = {
  ...clearCrew(), runs: [], runId: null, snap: null, flow: blankFlow(), conn: 'idle',
  drafts: {}, pos: {}, spark: {}, logs: [], details: {},
  hostLoaded: false, harnesses: [], models: {}, fleet: [], fleetDraft: null, fleetBusy: false, pipelines: [],
  huskies: [], builtinHuskies: [], huskyDraft: null, huskyError: null, fleetTab: 'models',
  settings: null, settingsLoading: false, settingsError: null,
  auth: { checked: false, enabled: false, authenticated: true, has_password: true, reason: null },
  version: null, updating: false,
  chat: null, chatSnap: null, plannerPick: null, proposalEdits: null,
  sel: [], selEdge: null, nodeTabRequest: null, view: { x: 80, y: 80, k: 1 }, glide: false,
  left: 'pipelines', bottom: null, right: null, size: { rail: 0, left: 268, bottom: 232, right: 0 },
  centerView: 'graph', focusCanvas: false, railCollapsed: null,
  inbox: false, palette: null, analysis: null, analysisData: null, analysisError: null, quick: null, drag: null, toast: null,
  derby: null, derbyData: null, derbyError: null, derbyPatches: {},
  narrow: false, m: { tab: 'inbox', stacks: { inbox: [], runs: [], launch: [], planner: [], fleet: [] } },
  timeline: { attempts: true, nudges: true, zoom: 1 },
};
export function set(patch) {
  S = { ...S, ...(typeof patch === 'function' ? patch(S) : patch) };
  subs.forEach((f) => f());
  queueMicrotask(syncChatDetailVisibility);
}
export function useStore() {
  const [, force] = useReducer((x) => x + 1, 0);
  useEffect(() => { subs.add(force); return () => subs.delete(force); }, []);
  return S;
}
// A clock for the live figures. Only the component that calls it re-renders
// each second while `live`, so an open form or dropdown elsewhere is left
// alone while a run is in flight.
export function useNow(live, ms = 1000) {
  const [now, setNow] = useState(live ? Date.now() : 0);
  useEffect(() => {
    if (!live) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [live, ms]);
  return live ? now : 0;
}

// ── api ────────────────────────────────────────────────────────────────────
function parseApiError(text, status, statusText) {
  if (text) {
    try {
      const parsed = JSON.parse(text);
      if (parsed && typeof parsed.error === 'string' && parsed.error) return parsed.error;
    } catch { /* plain text response */ }
    return text.replace(/^"|"$/g, '');
  }
  return `${status} ${statusText}`;
}
let runsTimer = null, versionTimer = null;
function stopBackground() {
  closeStream();
  if (chatEs) { chatEs.close(); chatEs = null; }
  if (runsTimer != null) { clearInterval(runsTimer); runsTimer = null; }
  if (versionTimer != null) { clearInterval(versionTimer); versionTimer = null; }
}
export function handleUnauthorized(reason = 'Session expired — sign in again.') {
  stopBackground();
  set({
    conn: 'idle',
    auth: {
      checked: true,
      enabled: true,
      authenticated: false,
      has_password: S.auth?.has_password !== false,
      reason,
    },
  });
}
export async function api(path, body, method) {
  const r = await fetch(path, body === undefined && !method ? undefined : {
    method: method || 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body ?? {}),
  });
  const text = await r.text();
  if (r.status === 401 && path !== '/api/auth/login') {
    handleUnauthorized('Session expired — sign in again.');
  }
  if (!r.ok) {
    const err = new Error(parseApiError(text, r.status, r.statusText));
    err.status = r.status;
    throw err;
  }
  return text ? JSON.parse(text) : null;
}
export async function checkAuth() {
  try {
    const r = await fetch('/api/auth/status', { cache: 'no-store' });
    if (!r.ok) {
      const fallback = { checked: true, enabled: false, authenticated: true, has_password: true, reason: null };
      set({ auth: fallback });
      return fallback;
    }
    const data = await r.json();
    const next = {
      checked: true,
      enabled: !!data.enabled,
      authenticated: !data.enabled || !!data.authenticated,
      has_password: data.has_password !== false,
      reason: S.auth?.reason || null,
    };
    set({ auth: next });
    return next;
  } catch {
    const fallback = { checked: true, enabled: false, authenticated: true, has_password: true, reason: null };
    set({ auth: fallback });
    return fallback;
  }
}
export async function login(password) {
  const r = await fetch('/api/auth/login', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ password }),
  });
  const text = await r.text();
  if (!r.ok) {
    const err = new Error(parseApiError(text, r.status, r.statusText));
    err.status = r.status;
    throw err;
  }
  set({
    auth: { checked: true, enabled: true, authenticated: true, has_password: true, reason: null },
  });
  await boot({ skipAuthCheck: true });
  return true;
}
export async function logout() {
  try {
    const r = await fetch('/api/auth/logout', { method: 'POST' });
    const text = await r.text();
    if (!r.ok) {
    const err = new Error(parseApiError(text, r.status, r.statusText));
    err.status = r.status;
    throw err;
  }
  } catch (e) {
    toast(`Sign out failed — the server did not revoke this session: ${e.message || e}`, 'error');
    return false;
  }
  stopBackground();
  set({
    ...clearCrew(), right: null, runs: [], runId: null, snap: null, flow: blankFlow(), conn: 'idle',
    drafts: {}, pos: {}, spark: {}, logs: [], details: {},
    hostLoaded: false, harnesses: [], models: {}, fleet: [], fleetDraft: null, pipelines: [],
    huskies: [], builtinHuskies: [], huskyDraft: null, huskyError: null,
    settings: null, settingsLoading: false, settingsError: null,
    chat: null, chatSnap: null, proposalEdits: null, sel: [], selEdge: null, nodeTabRequest: null,
    focusCanvas: false, centerView: 'graph',
    analysis: null, analysisData: null, analysisError: null,
    derby: null, derbyData: null, derbyError: null, derbyPatches: {},
    palette: null, quick: null, inbox: false,
    auth: {
      checked: true,
      enabled: true,
      authenticated: false,
      has_password: S.auth?.has_password !== false,
      reason: 'Signed out.',
    },
  });
  return true;
}
let toastT;
export function toast(text, kind = 'info') {
  clearTimeout(toastT);
  set({ toast: { text: String(text), kind, at: Date.now() } });
  toastT = setTimeout(() => set({ toast: null }), kind === 'error' ? 6000 : 2800);
}
const fail = (e) => toast(e.message || e, 'error');
const enc = encodeURIComponent;
const now = () => Math.floor(Date.now() / 1000);

function writeHash(hash) {
  if (typeof location === 'undefined') return;
  if (S.narrow && typeof history !== 'undefined') {
    try {
      const base = location.pathname + location.search;
      history.replaceState(history.state, '', hash ? `${base}#${hash}` : base);
      return;
    } catch { /* restrictive embedding: fall back to a normal hash write */ }
  }
  location.hash = hash;
}

// ── lazy node details ──────────────────────────────────────────────────────
// Compact run frames intentionally omit append-only transcript/output text.
// The selected node (and the open planner chat) fills those fields here; the
// overlay is keyed by run so switching runs can never reuse another run's text.
const detailKey = (runId, nodeId) => `${runId}\0${nodeId}`;
const detailFor = (s, runId, nodeId) => (runId ? s.details?.[detailKey(runId, nodeId)] : null);
const utf8len = (() => {
  const encoder = typeof TextEncoder !== 'undefined' ? new TextEncoder() : null;
  return (text) => encoder ? encoder.encode(text || '').length : unescape(encodeURIComponent(text || '')).length;
})();

function mergeDetailResponse(prev, r) {
  const replacing = r.reset || !prev;
  let turns = replacing ? [] : [...(prev.turns || [])];
  let tailLen = replacing ? 0 : (prev._tail_len || 0);
  if (!replacing && r.tail_turn && Number.isInteger(r.tail_turn.index) && turns[r.tail_turn.index]) {
    turns[r.tail_turn.index] = { ...turns[r.tail_turn.index], text: (turns[r.tail_turn.index].text || '') + r.tail_turn.text_append };
    tailLen = r.tail_turn.len;
  }
  const incoming = r.turns || [];
  if (replacing) turns = incoming;
  else turns.push(...incoming);
  if (incoming.length) tailLen = utf8len(incoming[incoming.length - 1]?.text || '');
  const output = (replacing ? '' : (prev.output || '')) + (r.output || '');
  const stderr = (replacing ? '' : (prev.stderr || '')) + (r.stderr || '');
  return {
    turns, output, stderr,
    messages: r.messages || [],
    proposal: r.proposal ?? null,
    session: r.session ?? null,
    detail_epoch: r.detail_epoch,
    detail_version: r.detail_version,
    transcript_version: r.transcript_version,
    output_version: r.output_version,
    stderr_version: r.stderr_version,
    turn_count: r.turn_count,
    output_len: r.output_len,
    stderr_len: r.stderr_len,
    _tail_len: tailLen,
    _rev: r.rev,
    _instance: r.instance,
    _detail_loaded: true,
  };
}

const detailInflight = new Map(), detailFailed = new Map();
function compactFor(runId, nodeId) {
  const snap = S.runId === runId ? S.snap : S.chat === runId ? S.chatSnap : null;
  return { rev: snap?.rev, instance: snap?.instance, node: snap?.nodes?.[nodeId] || null };
}
// Detail cursors belong to one stream instance: across a restart/reload the
// revision counter and detail epochs restart, so cached byte offsets (and even
// matching content versions, when the reload is lossless) cannot prove the
// entry still lines up with the stream.
function detailValidFor(existing, instance) {
  if (!existing) return null;
  if (instance != null && existing._instance != null && existing._instance !== instance) return null;
  return existing;
}
function compactNodeFor(runId, nodeId) {
  return compactFor(runId, nodeId).node;
}
async function loadNodeDetail(runId, nodeId) {
  const { rev: compactRev, instance, node: compact } = compactFor(runId, nodeId);
  const version = compact?.detail_version;
  const mainOrigin = S.runId === runId, chatOrigin = S.chat === runId;
  const mainGeneration = openGeneration, chatGen = chatGeneration;
  if (!version) return;
  const key = detailKey(runId, nodeId);
  const existing = detailValidFor(S.details?.[key], instance);
  if (existing?.detail_version === version || detailInflight.has(key)) return;
  if (existing?._rev != null && compactRev != null && existing._rev > compactRev) return;
  const failedAt = detailFailed.get(`${key}\0${version}`);
  if (failedAt && Date.now() - failedAt < 2000) return;
  // One fetch per detail key at a time. If the compact frame moves ahead while
  // a request is in flight, the continuation below fetches the missing suffix
  // after it lands instead of stacking parallel full reads.
  detailInflight.set(key, version);
  // Cursors are only sent for a same-instance entry; a cursorless request asks
  // for the full detail and the response comes back with `reset`.
  const sentCursors = !!(existing && existing.detail_epoch === compact.detail_epoch);
  try {
    const params = new URLSearchParams();
    if (sentCursors) {
      params.set('epoch', String(existing.detail_epoch));
      params.set('turns', String((existing.turns || []).length));
      params.set('tail', String(existing._tail_len || 0));
      params.set('output', String(existing.output_len ?? utf8len(existing.output)));
      params.set('stderr', String(existing.stderr_len ?? utf8len(existing.stderr)));
    }
    const qs = params.size ? `?${params}` : '';
    const r = await api(`/api/runs/${enc(runId)}/nodes/${enc(nodeId)}/details${qs}`);
    detailInflight.delete(key);
    detailFailed.delete(`${key}\0${version}`);
    // Detail responses are keyed by run, so they cannot render into another
    // run; still drop responses whose owner was switched away and back while
    // the request was in flight. Otherwise a stale large payload would be
    // reintroduced into the freshly cleared overlay cache (and could be older
    // than the compact frame of the reopened run). The drop must not strand
    // the panel: if the same node is current again (A→B→A), nobody else will
    // restart the load, so retrigger it here.
    const ownerCurrent = (mainOrigin && mainGeneration === openGeneration && S.runId === runId)
      || (chatOrigin && chatGen === chatGeneration && S.chat === runId);
    if (!ownerCurrent) {
      ensureNodeDetail(runId, nodeId);
      return;
    }
    const prev = detailValidFor(S.details?.[key], instance);
    if (sentCursors && !r.reset && prev && Array.isArray(r.turn_lens)) {
      // The suffix protocol can only grow the client's last turn. An ACP
      // continuation appended to an earlier turn (after a human or watchdog
      // entry) is invisible to it — detect the edit by comparing the frozen
      // prefix lengths and restart from a cursorless full read.
      const held = prev.turns || [];
      let mismatch = false;
      for (let i = 0; i < held.length - 1; i++) {
        if (r.turn_lens[i] !== utf8len(held[i]?.text || '')) { mismatch = true; break; }
      }
      if (mismatch) {
        const details = { ...S.details };
        delete details[key];
        set({ details });
        loadNodeDetail(runId, nodeId);
        return;
      }
    }
    const merged = mergeDetailResponse(prev, r);
    set({ details: { ...S.details, [key]: merged } });
    const current = compactNodeFor(runId, nodeId);
    const currentRev = compactFor(runId, nodeId).rev;
    if (current?.detail_version && current.detail_version !== merged.detail_version
      && (currentRev == null || r.rev == null || currentRev >= r.rev)) {
      // The compact frame is already at least as new as this detail response.
      // The accepted response is still a valid append/reset continuation of
      // the cursor we sent; fetch only the missing suffix. If the response
      // raced ahead of compact, wait for that frame instead of walking back.
      loadNodeDetail(runId, nodeId);
    }
  } catch (e) {
    if (detailInflight.get(key) === version) detailInflight.delete(key);
    // Mirror the success path's ownership guard: a failure finishing after the
    // operator switched runs/chats must not write a stale overlay back into the
    // cache. If the same owner is current again, retrigger the load because this
    // failed response cannot satisfy it.
    const ownerCurrent = (mainOrigin && mainGeneration === openGeneration && S.runId === runId)
      || (chatOrigin && chatGen === chatGeneration && S.chat === runId);
    if (!ownerCurrent) {
      ensureNodeDetail(runId, nodeId);
      return;
    }
    const failureKey = `${key}\0${version}`;
    detailFailed.set(failureKey, Date.now());
    if (!S.details?.[key]) console.warn(`node detail load failed for ${nodeId}:`, e);
    // A lazy-detail failure must be a visible retryable state, not an endless
    // skeleton. Keep only partial detail valid for this stream instance; carrying
    // a stale `_detail_loaded` across an instance reload would hide the error.
    // The next successful merge replaces this marker wholesale.
    const heldDetail = detailValidFor(S.details?.[key], instance) || {};
    set({ details: { ...S.details, [key]: { ...heldDetail, _detail_error: e?.message || String(e) } } });
    setTimeout(() => {
      detailFailed.delete(failureKey);
      if (S.chat === runId && nodeId === 'chat' && S.runId !== runId && !plannerVisible()) return;
      ensureNodeDetail(runId, nodeId);
    }, 2100);
  }
}
function ensureNodeDetail(runId, nodeId) {
  if (!runId || !nodeId) return;
  const { instance, node: compact } = compactFor(runId, nodeId);
  if (!compact?.detail_version) return;
  const existing = detailValidFor(S.details?.[detailKey(runId, nodeId)], instance);
  if (existing?.detail_version !== compact.detail_version) loadNodeDetail(runId, nodeId);
}
export function retryNodeDetail(runId, nodeId) {
  if (!runId || !nodeId) return;
  const key = detailKey(runId, nodeId);
  const prefix = `${key}\0`;
  for (const failureKey of detailFailed.keys()) if (failureKey.startsWith(prefix)) detailFailed.delete(failureKey);
  // Clear the visible error while the manual retry is in flight. The overlay
  // returns to its geometry-stable skeleton immediately instead of looking as
  // though Retry now did nothing; a repeated failure writes a fresh error.
  const { instance } = compactFor(runId, nodeId);
  const raw = S.details?.[key];
  if (raw?._detail_error) {
    const held = detailValidFor(raw, instance);
    const clean = held ? { ...held } : {};
    delete clean._detail_error;
    const details = { ...S.details };
    if (Object.keys(clean).length) details[key] = clean;
    else delete details[key];
    set({ details });
  }
  loadNodeDetail(runId, nodeId);
}
// Merge a compact node with its lazy detail overlay. The compact frame is
// authoritative for mutable metadata, with one revision-aware exception: a
// detail response can legitimately race ahead of the coalesced stream and carry
// a newer session handle. A later compact frame from the same stream must not
// erase that handle with its older `session: null` merely because it is spread
// last. When compact is at the same or newer revision, compact still wins.
function mergeCompactDetail(s, nodeId, base) {
  const detail = detailFor(s, s.runId, nodeId);
  if (!detail) return { ...base };
  const merged = { ...detail, ...base };
  const sameInstance = detail._instance == null || s.snap?.instance == null
    || detail._instance === s.snap.instance;
  if (sameInstance && detail._rev != null && s.snap?.rev != null && detail._rev > s.snap.rev
    && Object.prototype.hasOwnProperty.call(detail, 'session')) {
    merged.session = detail.session;
  }
  return merged;
}
export function runNode(s = S, nodeId) {
  const base = s.snap?.nodes?.[nodeId];
  if (!base) return base;
  return mergeCompactDetail(s, nodeId, base);
}
export function plannerNode(s = S) {
  const base = s.chatSnap?.nodes?.chat;
  if (!base) return base;
  const detail = detailFor(s, s.chat, 'chat') || {};
  let proposal = base.proposal_meta
    ? { ...(detail.proposal || {}), ...base.proposal_meta }
    : detail.proposal;
  if (proposal && base.proposal_meta && detail.proposal?.spec
    && detail.proposal.hash !== base.proposal_meta.hash) {
    // The compact frame already carries the next proposal's metadata while the
    // lazy detail still holds the previous spec. Merging them would let Place
    // or Run apply the old graph under the new hash confirmation — the server
    // hash guard cannot catch it because the hash itself matches. Without a
    // spec the actions stay disabled until the matching detail lands.
    const { spec, preview, ...metaOnly } = proposal;
    proposal = metaOnly;
  }
  return { ...detail, ...base, ...(proposal ? { proposal } : {}) };
}

// ── derived graph ──────────────────────────────────────────────────────────
// One list of canvas nodes: run tasks merged with their live snapshot, then
// drafts. Every node carries x/y and the fields the cards render.
export function nodes(s = S) {
  const out = [];
  const tasks = s.flow?.tasks || [];
  for (const t of tasks) {
    const n = s.snap?.nodes?.[t.id];
    if (s.runId && !n && s.snap) continue;
    const p = s.pos[t.id] || { x: 0, y: 0 };
    out.push({ ...(n ? mergeCompactDetail(s, t.id, n) : {}), task: t, id: t.id, harness: n?.harness || t.harness, model: n?.model ?? t.model, depends_on: n?.depends_on || t.depends_on || [],
      spawned_by: n?.spawned_by ?? t.spawned_by ?? null, reviews: n?.reviews ?? t.reviews ?? null, continues: n?.continues ?? t.continues ?? null,
      depth: n?.depth ?? 0, iteration: n?.iteration ?? null, review_round: n?.review_round ?? 0, review_verdict: n?.review_verdict ?? null,
      optional: n?.optional ?? !!t.optional, permission_mode: n?.permission_mode ?? t.permission_mode ?? s.flow?.permission_mode ?? null,
      status: n?.status || 'draft', x: p.x, y: p.y, draft: !s.runId });
  }
  for (const d of Object.values(s.drafts)) out.push({ ...d, task: d, permission_mode: d.permission_mode ?? s.flow?.permission_mode ?? null, status: 'draft', draft: true, depends_on: d.depends_on || [] });
  return out;
}
export const byId = (id) => nodes().find((n) => n.id === id);
export function edges(ns = nodes()) {
  const ids = new Set(ns.map((n) => n.id)), out = [];
  for (const n of ns) for (const d of n.depends_on) if (ids.has(d)) out.push([d, n.id]);
  for (const n of ns) for (const f of n.feeds || []) if (ids.has(f)) out.push([n.id, f]);
  return out;
}
export const draftCount = () => Object.keys(S.drafts).length + (S.runId ? 0 : (S.flow?.tasks.length || 0));
export function hasPlannerNode(s = S) {
  const all = [...(s?.flow?.tasks || []), ...Object.values(s?.drafts || {})];
  return all.some((t) => t && (t.husky === 'planner' || (Array.isArray(t.skills) && t.skills.includes('zori-subplanner'))));
}
export function openQuestions() {
  const out = [];
  for (const n of Object.values(S.snap?.nodes || {})) {
    for (const q of n.questions || []) if (!q.closed && q.answer == null) out.push({ node: n, q });
  }
  return out;
}
export const openQuestionCount = () => openQuestions().length;
export function attention() {
  const out = [];
  for (const n of Object.values(S.snap?.nodes || {})) {
    for (const q of n.questions || []) if (!q.closed && q.answer == null) out.push({ kind: 'question', node: n, q });
    if (n.status === 'failed' && !isCrew()) out.push({ kind: 'failed', node: n });
  }
  const stale = Object.values(S.snap?.nodes || {}).filter((n) => n.status === 'stale');
  if (stale.length) out.push({ kind: 'stale', nodes: stale });
  for (const action of S.snap?.pending_actions || []) {
    if (action.status === 'pending') out.push({ kind: 'action', action });
  }
  return out;
}
// Presentation model for a `spawn-batch` pending action (one approval for the
// whole subgraph). Tolerates missing/odd fields so a malformed action still
// renders a decidable card instead of throwing the whole inbox.
export const isBatchAction = (action) => action?.kind === 'spawn-batch';
const refList = (v) => (v == null || v === '' ? [] : (Array.isArray(v) ? v : [v]).map((x) => (typeof x === 'object' && x !== null ? x.id : x)).filter((x) => typeof x === 'string' && x));
const oneLine = (s) => (typeof s === 'string' ? s.split('\n').map((l) => l.trim()).find(Boolean) || '' : '');
export function batchActionView(action) {
  const raw = Array.isArray(action?.tasks) ? action.tasks : (action?.proposed_tasks ?? []);
  const tasks = (Array.isArray(raw) ? raw : []).filter((t) => t && typeof t === 'object');
  const rows = tasks.map((t) => {
    const depends_on = refList(t.depends_on), reviews = refList(t.reviews);
    return {
      id: typeof t.id === 'string' && t.id ? t.id : '?',
      spec: [t.husky ? `husky ${t.husky}` : '', t.harness || 'harness?', typeof t.model === 'string' ? t.model : ''].filter(Boolean).join(' · '),
      depends_on, reviews,
      independent: depends_on.length === 0 && reviews.length === 0,
      summary: oneLine(t.in),
    };
  });
  const relations = [];
  for (const r of rows) {
    if (r.independent) relations.push(`${r.id} independent`);
    for (const d of r.depends_on) relations.push(`${r.id} ← ${d}`);
    for (const t of r.reviews) relations.push(`${r.id} reviews ${t}`);
  }
  return {
    requester: typeof action?.requested_by === 'string' && action.requested_by ? action.requested_by : 'unknown agent',
    reason: oneLine(action?.reason),
    rows,
    count: rows.length,
    depth: typeof action?.depth === 'number' ? action.depth : null,
    relations,
    held: refList(action?.held_downstream),
  };
}

export function activePlannerProposal(s = S) {
  const p = plannerNode(s)?.proposal;
  return p?.status === 'proposed' && p.placed_at == null ? p : null;
}
export const proposalStatus = (p) => (p.valid ? (p.status === 'proposed' && !p.spec?.tasks && !p.preview ? 'syncing' : 'ready') : 'needs a fix');
export const urgent = () => attention().filter((a) => a.kind === 'question' || a.kind === 'action' || (a.kind === 'failed' && !a.node.optional)).length;

// ── bootstrapping ──────────────────────────────────────────────────────────
export async function boot({ skipAuthCheck = false } = {}) {
  if (!skipAuthCheck) {
    const auth = await checkAuth();
    if (auth.enabled && !auth.authenticated) return;
  }
  const [harnesses, fleet, settings] = await Promise.all([
    api('/api/harnesses').catch((e) => (fail(e), [])),
    api('/api/fleet').catch((e) => (fail(e), { models: [] })),
    api('/api/settings').catch((e) => { set({ settingsError: e.message }); fail(e); return null; }),
  ]);
  if (S.auth?.enabled && !S.auth.authenticated) return;
  set({ harnesses, ...fleetState(fleet), settings, hostLoaded: true });
  await refreshRuns();
  refreshPipelines();
  watchVersion();
  if (runsTimer != null) clearInterval(runsTimer);
  if (versionTimer != null) clearInterval(versionTimer);
  runsTimer = setInterval(refreshRuns, 5000);
  versionTimer = setInterval(watchVersion, 10 * 60 * 1000);
  const want = typeof location !== 'undefined' ? new URLSearchParams(location.hash.slice(1)).get('run') : null;
  const runs = S.runs.filter((r) => r.kind !== 'chat' && !r.chat_title);
  if (want) {
    openRun(want);
    if (S.narrow && isCrew()) import('./phone.js').then(({ showPhoneGraph }) => {
      if (S.narrow && S.runId === want) showPhoneGraph();
    });
  }
  else if (runs[0]?.status === 'running') openRun(runs[0].run_id);
}
export async function saveSettings(rawPath) {
  if (S.settingsLoading) throw new Error('Project folder is already being saved');
  set({ settingsLoading: true });
  try {
    const settings = await api('/api/settings', { default_cwd: rawPath }, 'PATCH');
    set({ settings, settingsError: null, settingsLoading: false });
    return settings.default_cwd;
  } catch (e) {
    set({ settingsLoading: false });
    throw e;
  }
}
export async function refreshRuns() {
  // An unchanged list does not re-render the console.
  try {
    const runs = await api('/api/runs');
    if (JSON.stringify(runs) !== JSON.stringify(S.runs)) set({ runs });
  } catch { /* the next tick retries */ }
}
export async function refreshPipelines() {
  try { set({ pipelines: await api('/api/flows') }); } catch (e) { fail(e); }
}

// ── version & self-update ──────────────────────────────────────────────────
export async function refreshVersion() {
  try { set({ version: await api('/api/version') }); }
  catch (e) { if (!S.version) set({ version: { version: null, phase: 'idle', error: e.message } }); }
  return S.version;
}
// The server checks GitHub in the background: follow it until the answer lands.
export async function watchVersion(poll = refreshVersion, wait = () => new Promise((r) => setTimeout(r, 1500)), tries = 40) {
  await poll();
  for (let i = 0; S.version?.phase === 'checking' && i < tries; i++) { await wait(); await poll(); }
  return S.version;
}
// Install the latest release and restart the console; the page reloads into
// the new version. The probe goes through the gap: no answer while the port
// is down, a 503 while the old server drains. Once either was seen, the next
// HTTP answer is the new binary whatever it says; otherwise only an answer
// naming another version counts. `idle` on the old version means the job gave up.
const probe = async () => {
  try { const r = await fetch('/api/version', { cache: 'no-store' }); return { status: r.status, body: r.ok ? await r.json() : null }; }
  catch { return { status: 0 }; }
};
export async function applyUpdate({ wait = () => new Promise((r) => setTimeout(r, 1000)), tries = 150, get = probe, reload = () => location.reload() } = {}) {
  const from = S.version?.version, to = S.version?.latest;
  if (S.updating) return false;
  set({ updating: true });
  try {
    await api('/api/update', {});
    toast(`Updating zori ${from} → ${String(to || '').replace(/^v/, '')} — the console restarts when done`);
    let wentDown = false;
    for (let i = 0; i < tries; i++) {
      if (i) await wait();
      const p = await get();
      if (p.status === 0 || p.status === 503) {
        wentDown = true;
        if (S.version?.phase !== 'restarting') set({ version: { ...S.version, phase: 'restarting' } });
        continue;
      }
      if (p.body) set({ version: p.body });
      if (wentDown || p.body?.version !== from) { reload(); return true; }
      if (p.body.phase === 'idle') { toast(p.body.error || 'The update did not restart zori', 'error'); return false; }
    }
    toast('zori did not come back after the update — start it again and reload', 'error');
    return false;
  } catch (e) { fail(e); return false; }
  finally { set({ updating: false }); }
}
export async function loadModels(harness, force) {
  if (S.models[harness] && !force) return;
  set({ models: { ...S.models, [harness]: { loading: true, models: [] } } });
  try {
    const list = await api(`/api/harnesses/${enc(harness)}/models${force ? '?refresh=1' : ''}`);
    set({ models: { ...S.models, [harness]: list } });
  } catch (e) {
    set({ models: { ...S.models, [harness]: { error: e.message, models: [] } } });
  }
}

const fleetState = (fleet) => ({
  fleet: fleet.models || [],
  huskies: fleet.huskies || [],
  builtinHuskies: fleet.builtin_huskies || [],
});

export function editHuskies() {
  if (S.fleetBusy || S.huskyDraft) return;
  set({ huskyDraft: S.huskies, huskyError: null });
}

export async function saveHuskies() {
  if (!S.huskyDraft || S.fleetBusy) return;
  set({ fleetBusy: true, huskyError: null });
  try {
    const fleet = await api('/api/fleet', { models: S.fleet, huskies: S.huskyDraft }, 'PUT');
    set({ ...fleetState(fleet), huskyDraft: null });
  } catch (e) { set({ huskyError: e.message }); }
  finally { set({ fleetBusy: false }); }
}

export async function editFleet() {
  set({ left: 'fleet', fleetTab: 'models', railCollapsed: false, focusCanvas: false });
  if (S.fleetDraft || S.fleetBusy || !S.harnesses.length) return;
  set({ fleetBusy: true });
  try {
    const fleet = await api('/api/fleet');
    set({ ...fleetState(fleet), fleetDraft: fleet.models });
  } catch (e) { fail(e); }
  finally { set({ fleetBusy: false }); }
}
export function toggleFleetModel(harness, model) {
  if (!S.fleetDraft || S.fleetBusy) return;
  const matches = (pick) => pick.harness === harness && pick.model === model;
  set({ fleetDraft: S.fleetDraft.some(matches)
    ? S.fleetDraft.filter((pick) => !matches(pick))
    : [...S.fleetDraft, { harness, model }] });
}
export async function saveFleet() {
  if (!S.fleetDraft || S.fleetBusy) return;
  set({ fleetBusy: true });
  try {
    const fleet = await api('/api/fleet', { models: S.fleetDraft }, 'PUT');
    set({ ...fleetState(fleet), fleetDraft: null });
  } catch (e) { fail(e); }
  finally { set({ fleetBusy: false }); }
}

// Crew snapshots carry high-water marks, never the transcript. One worker per
// resource follows the newest frame. A different instance owns fresh cursors.
export const isCrew = (s = S) => s.snap?.kind === 'crew' || s.flow?.mode === 'crew';
export const crewLive = (inv) => ['queued', 'running', 'waiting-operator', 'waiting-reply'].includes(inv.status);
export const crewPath = (id, path) => `/api/runs/${enc(id)}/crew/${path}`;
function blankComposer() { return { to: [], body: '', new_session: false }; }
export const CREW_LINK_TTL_MS = 4000;
export const CREW_LINK_FADE_MS = 350;
export const CREW_LINK_DOT_MS = 450;

function stopCrewLinkTimer() {
  if (crewLinkTimer != null) { clearTimeout(crewLinkTimer); crewLinkTimer = null; }
}
function scheduleCrewLinks(links) {
  stopCrewLinkTimer();
  if (!links?.length) return;
  const nextAt = Math.min(...links.map(l => l.expiresAt));
  const wait = Math.max(16, nextAt - Date.now() + 20);
  crewLinkTimer = setTimeout(() => {
    crewLinkTimer = null;
    const nowMs = Date.now();
    const kept = pruneCrewLinks(S.crewLinks, nowMs);
    if (kept.length !== (S.crewLinks?.length || 0)) set({ crewLinks: kept });
    scheduleCrewLinks(kept);
  }, wait);
}

// Extract card-to-card directed pairs and highlightable member cards from a
// CrewMessage. Uses msg.author and msg.to[] directly (including reply_to),
// skips system messages, and ignores missing/non-card endpoints.
export function crewMessageRoute(msg, memberIds) {
  if (!msg || msg.author === 'system' || msg.kind === 'system') return { pairs: [], members: [] };
  const ids = memberIds instanceof Set ? memberIds : new Set(memberIds || []);
  const toList = Array.isArray(msg.to) ? [...new Set(msg.to)] : [];
  const members = [];
  const addMember = (id) => { if (id && id !== 'user' && ids.has(id) && !members.includes(id)) members.push(id); };
  addMember(msg.author);
  for (const t of toList) addMember(t);
  const pairs = [];
  if (msg.author && msg.author !== 'user' && ids.has(msg.author)) {
    for (const to of toList) {
      if (to && to !== msg.author && ids.has(to)) pairs.push({ key: `${msg.author}>${to}`, from: msg.author, to });
    }
  }
  return { pairs, members };
}

export function pruneCrewLinks(links, nowMs = Date.now()) {
  return (links || []).filter(l => l.expiresAt > nowMs);
}

export function nextCrewLinks(currentLinks, freshMsgs, memberIds, { afterReconnect = false, nowMs = Date.now(), refNowMs = nowMs } = {}) {
  const active = new Map(pruneCrewLinks(currentLinks, nowMs).map(l => [l.key, l]));
  const newestTs = Math.max(0, ...freshMsgs.map(m => (Number.isFinite(m?.created_at) ? m.created_at * 1000 : 0)));
  const clockRef = Math.max(refNowMs, newestTs);
  let changed = active.size !== (currentLinks?.length || 0);
  for (const msg of freshMsgs) {
    if (afterReconnect) {
      if (!Number.isFinite(msg?.created_at)) continue;
      if (clockRef - msg.created_at * 1000 > CREW_LINK_TTL_MS) continue;
    } else if (newestTs && Number.isFinite(msg?.created_at) && newestTs - msg.created_at * 1000 > CREW_LINK_TTL_MS) {
      continue;
    }
    const { pairs } = crewMessageRoute(msg, memberIds);
    for (const p of pairs) {
      const prev = active.get(p.key);
      active.set(p.key, {
        key: p.key, from: p.from, to: p.to,
        startedAt: nowMs, expiresAt: nowMs + CREW_LINK_TTL_MS,
        seq: msg.seq, pulse: (prev?.pulse || 0) + 1,
      });
      changed = true;
    }
  }
  return changed ? [...active.values()] : currentLinks || [];
}

export function previewCrewMessage(msgId) {
  const next = msgId || null;
  if (S.crewPreviewMsg !== next) set({ crewPreviewMsg: next });
}
export function clearCrewPreview(msgId = null) {
  if (S.crewPreviewMsg == null) return;
  if (msgId == null || S.crewPreviewMsg === msgId) set({ crewPreviewMsg: null });
}

function clearCrew() {
  stopCrewLinkTimer();
  failoverInFlight.clear();
  return { crewCursor: null, crewCompose: blankComposer(), crewTab: 'Chat', crewMember: null, crewMemberError: null,
    crewAttempt: null, crewWorkspace: null, crewWorkspaceError: null, crewTrunk: null, crewTrunkError: null,
    crewWorkspaceOpen: false, crewLinks: [], crewPreviewMsg: null, failoverOps: {} };
}
function crewCursor(id, instance) {
  return { id, instance, msgSeq: 0, invSeq: 0, seenMsgSeq: 0, msgBootstrapped: false, afterReconnect: false,
    messages: [], invocations: [], artifacts: {}, loaded: {}, pending: {}, errors: {} };
}

async function followCrew(c, type) {
  if (c.pending[type]) return;
  c.pending[type] = true;
  delete c.errors[type];
  try {
    while (S.crewCursor === c) {
      const frame = S.snap.crew;
      const messages = type === 'messages', files = type === 'artifacts';
      const key = messages ? 'msgSeq' : 'invSeq';
      const target = messages ? frame.last_message_seq : frame.last_invocation_seq;
      const version = files ? frame.artifacts_count : frame.version;
      if (files) {
        if (c.loaded[type] === version || !version) break;
        const page = await api(crewPath(c.id, type));
        if (S.crewCursor !== c) return;
        for (const file of page.artifacts) c.artifacts[file.id] = file;
      } else {
        // Invocation status and attempt nonce can change without a new seq.
        // Refetch only the mutable suffix when the frame changes in place.
        let after = c[key];
        if (type === 'invocations' && c.loaded[type] !== version && after >= target) {
          const open = c.invocations.find(crewLive);
          if (open) after = open.seq - 1;
        }
        if (!target || after >= target) {
          if (messages) { c.msgBootstrapped = true; c.afterReconnect = false; }
          break;
        }
        const rows = new Map(c[type].map(row => [row.id, row]));
        const freshMsgs = [];
        do {
          const page = await api(crewPath(c.id, `${type}?after_seq=${after}`));
          if (S.crewCursor !== c) return;
          for (const row of page[type]) {
            if (messages && row.seq > c.seenMsgSeq) freshMsgs.push(row);
            rows.set(row.id, row);
          }
          if (messages) Object.assign(c.artifacts, page.artifacts);
          const next = page.next_after_seq ?? page[type].at(-1)?.seq;
          if (!(next > after)) throw new Error('Crew history cursor did not advance');
          after = next;
          if (!page.has_more) break;
        } while (true);
        const previous = c[key];
        c[type] = [...rows.values()];
        c[key] = Math.max(c[key], after);
        if (messages) {
          const wasBootstrapped = c.msgBootstrapped;
          const wasReconnected = c.afterReconnect;
          c.msgBootstrapped = true;
          c.afterReconnect = false;
          c.seenMsgSeq = Math.max(c.seenMsgSeq, c.msgSeq);
          if (wasBootstrapped && freshMsgs.length) {
            const memberIds = new Set(Object.keys(S.snap?.nodes || {}));
            const nowMs = Date.now();
            const refNowMs = Math.max(nowMs, (S.snap?.updated_at || 0) * 1000);
            const nextLinks = nextCrewLinks(S.crewLinks, freshMsgs, memberIds, { afterReconnect: wasReconnected, nowMs, refNowMs });
            if (nextLinks !== S.crewLinks) {
              set({ crewLinks: nextLinks });
              scheduleCrewLinks(nextLinks);
            }
          }
        }
        if (after < target) throw new Error('Crew history is incomplete');
        // During fan-out, one invocation may finish as another is appended.
        // Reconcile older live rows only if they disagree with this snapshot.
        if (after > previous && !messages && c.invocations.some(i => {
          if (!crewLive(i) || i.seq > previous) return false;
          if (i.status === 'queued') return !frame.queues?.[i.member]?.includes(i.id);
          if (i.status === 'waiting-reply') return !frame.waiting_replies?.[i.member];
          const current = frame.active_invocations?.[i.member];
          return current?.id !== i.id || current.status !== i.status || current.attempt_nonce !== i.attempt_nonce;
        })) continue;
      }
      c.loaded[type] = version;
      set({ crewCursor: c });
    }
  } catch (e) {
    c.errors[type] = e.message;
  } finally {
    delete c.pending[type];
    if (S.crewCursor === c) set({ crewCursor: c });
  }
}
export function syncCrew() {
  const c = S.crewCursor;
  if (!c || !S.snap?.crew) return;
  return Promise.all(['messages', 'invocations', 'artifacts'].map(type => followCrew(c, type)));
}

let crewWorkspaceRequest = 0;
export async function syncCrewWorkspace(force = false) {
  const run = S.runId, crew = S.snap?.crew;
  if (!run || !crew?.workspace) return null;
  if (!force && S.crewWorkspace?.version === crew.version && S.crewWorkspace.instance === S.snap.instance) {
    return S.crewWorkspace;
  }
  const request = ++crewWorkspaceRequest, instance = S.snap.instance;
  try {
    const workspace = await api(crewPath(run, 'workspace'));
    let trunk = null, trunkError = null;
    if (workspace.workspace === 'worktree') {
      try { trunk = await api(crewPath(run, 'trunk')); }
      catch (e) { trunkError = e.message; }
    }
    if (request !== crewWorkspaceRequest || S.runId !== run || S.snap?.instance !== instance) return null;
    set({ crewWorkspace: { ...workspace, instance, version: crew.version, at: Date.now() },
      crewWorkspaceError: null, crewTrunk: trunk, crewTrunkError: trunkError });
    return workspace;
  } catch (e) {
    if (request === crewWorkspaceRequest && S.runId === run) set({ crewWorkspaceError: e.message });
    return null;
  }
}
export function openCrewWorkspace(open = true) {
  set({ crewWorkspaceOpen: open });
  if (open) syncCrewWorkspace(true);
}

export function newCrew() {
  newCanvas();
  set({ flow: { name: '', mode: 'crew', cwd: S.settings?.default_cwd || '', tasks: [],
    permission_mode: 'bypass', max_parallel: 2, crew: { max_parallel: 2, max_autonomous_hops: 12, max_ask_depth: 6,
      max_queue_per_member: 32, history_window: 5, skill: true } },
    right: 'crew-chat', centerView: 'graph', focusCanvas: false });
}
export async function createCrew() {
  const flow = S.flow;
  const tasks = flow.tasks.map(t => serverTask({ ...t, ...S.pos[t.id] }));
  try {
    const { run_id } = await api('/api/crews', { name: flow.name.trim(), cwd: flow.cwd.trim(),
      permission_mode: flow.permission_mode, max_parallel: flow.max_parallel, crew: flow.crew, tasks });
    if (S.flow === flow) await openRun(run_id);
    refreshRuns();
  } catch (e) { fail(e); }
}
export async function crewAction(path, body = {}) {
  try { return await api(crewPath(S.runId, path), body); }
  catch (e) { fail(e); return null; }
}
export function toggleRecipient(id) {
  const { to } = S.crewCompose;
  set({ right: 'crew-chat', focusCanvas: false, crewTab: 'Chat',
    crewCompose: { ...S.crewCompose, to: to.includes(id) ? to.filter(x => x !== id) : [...to, id] } });
}
export function showCrewChat(tab = 'Chat') {
  set({ right: 'crew-chat', focusCanvas: false, crewTab: tab, crewAttempt: null, sel: [] });
}
export function validMemberId(id) {
  return typeof id === 'string' && /^[a-z0-9][a-z0-9_-]{0,39}$/.test(id) && !['user','system','operator','self','all'].includes(id);
}
export async function saveMember(task, original) {
  const id = S.runId;
  if (!validMemberId(task.id) || (task.id !== original && S.flow.tasks.some(t => t.id === task.id))) {
    toast('Choose a unique lowercase name starting with a letter or digit', 'error');
    return false;
  }
  const saved = serverTask(task);
  if (!id) {
    remember();
    const pos = { ...S.pos };
    if (original && original !== saved.id) {
      pos[saved.id] = pos[original];
      delete pos[original];
    }
    const tasks = original ? S.flow.tasks.map(t => t.id === original ? saved : t) : [...S.flow.tasks, saved];
    set({ flow: { ...S.flow, tasks }, pos: layout(tasks.map(t => ({ ...t, pos: pos[t.id] || t.pos })), true) });
  } else if (original) {
    if (!await updatePendingNode(original, saved)) return false;
  } else {
    const error = await patch({ add: [saved] });
    if (error) {
      if (S.runId === id) set({ crewMemberError: error });
      return false;
    }
  }
  if (id !== S.runId) return false;
  set({ crewMember: null, crewMemberError: null });
  if (!original && typeof requestAnimationFrame === 'function') requestAnimationFrame(() => import('./canvas.js').then(c => c.fitView()));
  return true;
}

// ── opening runs and flows ─────────────────────────────────────────────────
// /flow reads are independent fetches, but mutations are ordered on the
// server. When two reads are in flight, only the latest-started read for a run
// may land in the Brief; otherwise a slow first response can reintroduce a
// superseded task spec and the next full-Task save silently drops the second
// correction. Reopening the run starts a newer read and therefore invalidates
// every earlier one.
const flowFetchTokens = new Map();
// Every accepted /flow response lays out the graph, not only the one openRun
// is waiting for: positions are derived from the flow itself (task.pos) with
// live dragged positions overlaid, so whichever read wins the token race must
// leave the canvas positioned. A flow-only apply after openRun cleared S.pos
// otherwise strands every card at (0,0).
const applyFlowLayout = (flow) => set({ flow, pos: { ...layout(flow.tasks, flow.mode === 'crew'), ...S.pos } });
async function fetchRunFlow(runId, apply = applyFlowLayout) {
  const token = (flowFetchTokens.get(runId) || 0) + 1;
  flowFetchTokens.set(runId, token);
  const flow = await api(`/api/runs/${enc(runId)}/flow`);
  if (S.runId === runId && flowFetchTokens.get(runId) === token) apply(flow);
  return flow;
}
let es = null, openGeneration = 0;
function closeStream() {
  if (es) es.close();
  es = null;
  if (pendingT != null) clearTimeout(pendingT);
  pendingT = null;
  pendingSnap = null;
}
export async function openRun(id) {
  closeStream();
  const generation = ++openGeneration;
  // The same run (drafts just launched into it) keeps its snapshot, selection
  // and positions; a new run from the draft canvas keeps its cards and
  // positions, so the canvas is not torn down and rebuilt around the launch.
  const crew = S.runs.some(r => r.run_id === id && r.kind === 'crew');
  const same = S.runId === id, compose = !same && S.runId == null && !isCrew() && !crew;
  if (!same) undo.length = 0;
  set({
    ...(!same && { ...clearCrew(), ...(isCrew() && { right: null }), ...(crew && { right: 'crew-chat', centerView: 'graph', focusCanvas: false }) }),
    runId: id, snap: same ? S.snap : null,
    ...(compose ? {} : { flow: crew ? { ...blankFlow(), mode: 'crew' } : blankFlow(), pos: {} }),
    drafts: {}, details: same ? S.details : {},
    sel: same ? S.sel : [], selEdge: null, nodeTabRequest: same ? S.nodeTabRequest : null,
    analysis: null, analysisData: null, analysisError: null,
    derby: null, derbyData: null, derbyError: null, derbyPatches: {},
    logs: [], spark: {}, conn: 'connecting',
  });
  writeHash(`run=${enc(id)}`);

  // The subscription is the one initial state read: its first compact frame is
  // authoritative, and it is opened before the independent flow fetch so a
  // mutation cannot fall between the two. Reconnects use the same single frame.
  const stream = new EventSource(`/api/runs/${enc(id)}/ui-events`);
  es = stream;
  // Frames are self-contained. Hold only the newest one while /flow is in
  // flight; applying one against a blank flow would look like graph growth and
  // trigger a redundant second /flow fetch.
  let flowReady = false, heldFrame = null;
  const flushFrame = () => {
    if (!flowReady || heldFrame == null || generation !== openGeneration || S.runId !== id) return;
    const data = heldFrame;
    heldFrame = null;
    onSnapshot(id, JSON.parse(data));
  };
  stream.addEventListener('run', (ev) => {
    if (generation !== openGeneration) return;
    if (flowReady) onSnapshot(id, JSON.parse(ev.data));
    else heldFrame = ev.data;
  });
  stream.onopen = () => {
    if (generation === openGeneration && S.runId === id) set({ conn: 'live' });
  };
  stream.onerror = () => {
    if (generation !== openGeneration || S.runId !== id) return;
    if (S.crewCursor?.id === id) S.crewCursor.afterReconnect = true;
    set({ conn: 'reconnecting' });
    if (S.auth?.enabled) {
      checkAuth().then((st) => {
        if (st.enabled && !st.authenticated) handleUnauthorized('Session expired — sign in again.');
      });
    }
  };

  try {
    await fetchRunFlow(id, (flow) => {
      set({ flow, pos: { ...layout(flow.tasks, flow.mode === 'crew'), ...(same || compose ? S.pos : {}) } });
    });
    if (generation !== openGeneration || S.runId !== id) return;
    flowReady = true;
    flushFrame();
    if (!same) requestAnimationFrame(() => import('./canvas.js').then((c) => c.fitView()));
  } catch (e) {
    flowReady = true;
    flushFrame();
    if (generation === openGeneration && S.runId === id) fail(e);
  }
}
// The server already coalesces progress to four compact frames a second. This
// small client-side window is only a render batcher; it is keyed to the run so
// A→B→A navigation cannot let an old timer discard a newer run's frame.
const FRAME_MS = 150;
let pendingSnap = null, pendingT = null, pendingId = null;
async function onSnapshot(id, snap) {
  if (S.runId !== id) return;
  if (snap.rev != null && snap.rev === S.snap?.rev && snap.instance === S.snap?.instance && snap.crew?.version === S.snap?.crew?.version) {
    if (snap.crew && Object.keys(S.crewCursor?.errors || {}).length) syncCrew();
    return;
  }
  pendingSnap = snap;
  pendingId = id;
  if (pendingT == null) pendingT = setTimeout(() => {
    pendingT = null;
    const next = pendingSnap, run = pendingId;
    pendingSnap = null;
    pendingId = null;
    if (next && S.runId === run) applySnapshot(run, next);
  }, FRAME_MS);
}
export async function applySnapshot(id, snap) {
  pendingSnap = null;
  if (S.runId !== id) return;
  const prev = S.snap, logs = [...S.logs], spark = { ...S.spark };
  for (const n of Object.values(snap.nodes)) {
    const p = prev?.nodes?.[n.id];
    const stderr = n.stderr || n.stderr_preview || '';
    if (p && p.status !== n.status) logs.push([now(), n.status, `[${n.id}] ${n.status}${n.status === 'failed' ? ' — ' + stderr.split('\n')[0] : ''}`]);
    if (p && (n.nudges?.length || 0) > (p.nudges?.length || 0)) logs.push([now(), 'watch', `[${n.id}] watchdog intervened`]);
    if (prev && !p && n.spawned_by) logs.push([now(), 'spawn', `[${n.id}] spawned by ${n.spawned_by}${n.reviews ? ` to review ${n.reviews}` : ''}`]);
    if (n.review_verdict && JSON.stringify(p?.review_verdict || null) !== JSON.stringify(n.review_verdict)) {
      logs.push([now(), 'verdict', `[${n.id}] verdict ${n.review_verdict.verdict} on ${n.review_verdict.target}`]);
    }
    if (n.status === 'running') {
      const delta = n.progress?.activity_events != null
        ? n.progress.activity_events - (p?.progress?.activity_events || 0)
        : (n.progress?.bytes || 0) - (p?.progress?.bytes || 0);
      spark[n.id] = [...(spark[n.id] || []).slice(-43), Math.max(0, delta)];
    }
  }
  for (const action of snap.pending_actions || []) {
    const old = (prev?.pending_actions || []).find((x) => x.id === action.id);
    if (!old) logs.push([now(), 'action', `[${action.id}] ${action.kind} proposed by ${action.requested_by}`]);
    else if (old.status !== action.status) logs.push([now(), 'action', `[${action.id}] ${action.status}`]);
  }
  const known = new Set(S.flow.tasks.map((t) => t.id));
  // A focused run executes part of its flow: unknown ids mean growth, while a
  // changed dependency list on a subsequent frame means the review loop rewired
  // downstream nodes. Skip the count/dep comparison on the initial snapshot so
  // openRun does not redundantly refetch /flow when every node is already known.
  const depSig = (st) => Object.fromEntries(Object.entries(st?.nodes || {}).map(([id, n]) => [id, (n.depends_on || []).join('\0')]));
  const beforeDeps = depSig(prev), afterDeps = depSig(snap);
  const changed = Object.keys(snap.nodes).some((k) => !known.has(k))
    || (prev != null && (Object.keys(afterDeps).length !== Object.keys(beforeDeps).length
      || Object.entries(afterDeps).some(([id, deps]) => beforeDeps[id] != null && beforeDeps[id] !== deps)));
  const crew = snap.kind === 'crew' && snap.crew;
  const fresh = crew && (S.crewCursor?.id !== id || S.crewCursor.instance !== snap.instance);
  if (fresh) stopCrewLinkTimer();
  if (crew && !fresh && S.crewCursor?.afterReconnect && S.crewCursor.msgSeq >= (crew.last_message_seq || 0)) {
    S.crewCursor.afterReconnect = false;
  }
  const openFailoverIds = new Set((snap.pending_actions || []).filter((a) => a.kind === 'failover' && a.status === 'pending').map((a) => `${id}:${a.id}`));
  let nextFailoverOps = S.failoverOps;
  if (S.failoverOps && Object.keys(S.failoverOps).length) {
    let pruned = false;
    const kept = {};
    for (const [k, v] of Object.entries(S.failoverOps)) {
      if (openFailoverIds.has(k)) kept[k] = v;
      else { failoverInFlight.delete(k); pruned = true; }
    }
    if (pruned) nextFailoverOps = kept;
  }
  set({ snap, logs: logs.slice(-500), spark,
    ...(nextFailoverOps !== S.failoverOps && { failoverOps: nextFailoverOps }),
    ...(fresh && { crewCursor: crewCursor(id, snap.instance), crewLinks: [], crewPreviewMsg: null }),
    ...(crew && !prev && { right: 'crew-chat', centerView: 'graph', focusCanvas: false }),
    ...(crew && { crewCompose: { ...S.crewCompose, to: S.crewCompose.to.filter(m => Object.hasOwn(snap.nodes, m)) } }),
  });
  if (crew && (fresh || prev?.crew?.version !== crew.version)) {
    syncCrew();
    const staleWorkspace = !S.crewWorkspace?.at || Date.now() - S.crewWorkspace.at > 4000;
    if (crew.workspace && (fresh || staleWorkspace || prev?.crew?.workspace !== crew.workspace)) syncCrewWorkspace();
  }
  if (S.sel[0] && !S.crewAttempt) ensureNodeDetail(id, S.sel[0]);
  if (S.analysis?.node) ensureNodeDetail(id, S.analysis.node);
  if (S.derby?.node) ensureNodeDetail(id, S.derby.node);
  if (changed) {
    await fetchRunFlow(id).catch(() => null);
  }
}
export function newCanvas() {
  undo.length = 0;
  closeStream();
  set({ ...clearCrew(), ...(isCrew() && { right: null }) });
  writeHash('');
  set({ runId: null, snap: null, flow: blankFlow(), drafts: {}, details: {}, pos: {}, sel: [], selEdge: null, nodeTabRequest: null, analysis: null, analysisData: null, analysisError: null, derby: null, derbyData: null, derbyError: null, derbyPatches: {}, logs: [], conn: 'idle' });
}
export async function openPipeline(path) {
  try {
    const { flow } = await api(`/api/flows/open?path=${enc(path)}`);
    const crewFlow = flow?.mode === 'crew';
    const nextFlow = crewFlow ? {
      ...flow,
      cwd: flow.cwd || S.settings?.default_cwd || '',
      permission_mode: flow.permission_mode || 'bypass',
      max_parallel: flow.max_parallel ?? 2,
      crew: {
        max_parallel: 2, max_autonomous_hops: 12, max_ask_depth: 6,
        max_queue_per_member: 32, history_window: 5, skill: true,
        ...(flow.crew || {}),
      },
    } : flow;
    closeStream();
    writeHash('');
    undo.length = 0;
    set({
      ...clearCrew(),
      right: crewFlow ? 'crew-chat' : (isCrew() ? null : S.right),
      ...(crewFlow ? { centerView: 'graph', focusCanvas: false } : {}),
      runId: null, snap: null, analysis: null, analysisData: null, analysisError: null,
      derby: null, derbyData: null, derbyError: null, derbyPatches: {},
      flow: nextFlow, drafts: {}, details: {},
      pos: layout(nextFlow.tasks, crewFlow),
      sel: [], selEdge: null, nodeTabRequest: null, logs: [], conn: 'idle', pipelinePath: path,
    });
    if (typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(() => import('./canvas.js').then((c) => c.fitView()));
    }
  } catch (e) { fail(e); }
}

// The report and its UTF-16 offsets belong to the same response. Never mix
// snapshots of source output into the report, or let an older GET replace it.
let analysisRequest = 0;
export function openAnalysis(node) {
  const n = byId(node);
  if (!S.runId || n?.task?.view !== 'compare' || n.draft) return;
  ++analysisRequest;
  set({ analysis: { node, idea: null, view: 'idea', report: null, chat: false }, analysisData: null, analysisError: null });
  ensureNodeDetail(S.runId, node);
}
export function closeAnalysis() {
  ++analysisRequest;
  set({ analysis: null, analysisData: null, analysisError: null });
}
export async function fetchCompare(node) {
  const run = S.runId, request = ++analysisRequest;
  const current = () => request === analysisRequest && S.runId === run && S.analysis?.node === node;
  const derby = byId(node)?.task?.view === 'derby';
  try {
    const report = await api(derby ? `/api/runs/${enc(run)}/derby/${enc(node)}?as=compare` : `/api/runs/${enc(run)}/compare/${enc(node)}`);
    if (current()) set({ analysisData: report, analysisError: null });
  } catch (err) {
    if (current()) set({ analysisError: err.message });
  }
}

// ── derby ──────────────────────────────────────────────────────────────────
let derbyRequest = 0;
export function openDerby(node) {
  const n = byId(node);
  if (!S.runId || n?.task?.view !== 'derby' || n.draft) return;
  ++derbyRequest;
  patchRequests.clear();
  set({ derby: { node, tab: 'overview', arm: null, file: null, cell: null, report: null, apply: null, jump: null }, derbyData: null, derbyError: null, derbyPatches: {} });
  ensureNodeDetail(S.runId, node);
}
export function closeDerby() {
  ++derbyRequest;
  patchRequests.clear();
  set({ derby: null, derbyData: null, derbyError: null, derbyPatches: {} });
}
export async function fetchDerby(node) {
  const run = S.runId, request = ++derbyRequest;
  const current = () => request === derbyRequest && S.runId === run && S.derby?.node === node;
  try {
    const report = await api(`/api/runs/${enc(run)}/derby/${enc(node)}`);
    if (current()) {
      patchRequests.clear();
      set({ derbyData: report, derbyError: null, derbyPatches: {} });
    }
  } catch (err) {
    if (current()) set({ derbyError: err.message });
  }
}
const patchRequests = new Map();
export function fetchPatch(node, arm) {
  const run = S.runId;
  const url = `/api/runs/${enc(run)}/derby/${enc(node)}?part=patch&arm=${enc(arm)}`;
  if (S.derby?.node !== node) return;
  const cached = S.derbyPatches[arm];
  if (cached?.text != null) return Promise.resolve(cached);
  if (patchRequests.has(url)) return patchRequests.get(url);
  const request = fetch(url).then(async (response) => {
    const text = await response.text();
    if (response.status === 401) handleUnauthorized('Session expired — sign in again.');
    if (!response.ok) throw new Error(parseApiError(text, response.status, response.statusText));
    return { text };
  }).catch((error) => ({ error: error.message })).then((patch) => {
    if (patchRequests.get(url) === request) {
      patchRequests.delete(url);
      if (S.runId === run && S.derby?.node === node) set({ derbyPatches: { ...S.derbyPatches, [arm]: patch } });
    }
    return patch;
  });
  patchRequests.set(url, request);
  set({ derbyPatches: { ...S.derbyPatches, [arm]: { loading: true } } });
  return request;
}
export function openDerbyCompare(node) {
  if (!S.derby || S.derby.node !== node) return;
  ++analysisRequest;
  set({ analysis: { node, idea: null, view: 'idea', report: null, chat: false }, analysisData: null, analysisError: null });
}

// Propagate errors to the analysis composer so the question and quote stay
// editable together if the session rejects the message.
export async function sendAnalysisMessage(node, text, question) {
  if (question) await api(`/api/runs/${enc(S.runId)}/answer`, { node, text, question_id: question.id });
  else await runAction(S.runId, 'steer', { node, text });
}

// ── panels & selection ─────────────────────────────────────────────────────
export function toggle(side, id) {
  const next = S[side] === id ? null : id;
  const patch = { [side]: next };
  if (next) patch.focusCanvas = false;
  if (side === 'left' && next) patch.railCollapsed = false;
  set(patch);
}
export function setCenterView(view) {
  if (!CENTER_VIEWS.includes(view)) return;
  set({ centerView: view });
}
export function setFocusCanvas(on) {
  set({ focusCanvas: !!on });
}
export function toggleRail(next) {
  set({ railCollapsed: typeof next === 'boolean' ? next : !S.railCollapsed });
}
export function select(id, additive = false) {
  if (S.crewAttempt) set({ crewAttempt: null });
  if (!id) return set({ sel: [], nodeTabRequest: null });
  const sel = additive ? (S.sel.includes(id) ? S.sel.filter((s) => s !== id) : [...S.sel, id]) : [id];
  set({ sel, selEdge: null, nodeTabRequest: null });
  if (sel.length === 1) ensureNodeDetail(S.runId, sel[0]);
}
export function focusNode(id, tab = 'Transcript') {
  select(id);
  set({ right: 'node', focusCanvas: false, nodeTabRequest: { runId: S.runId, id, tab } });
}

// ── graph edits ────────────────────────────────────────────────────────────
// Local state (drafts, compose-mode tasks, positions) is undoable; edits
// already sent to a live run are not.
const undo = [];
const remember = () => { undo.push(JSON.stringify({ drafts: S.drafts, flow: S.flow, pos: S.pos })); if (undo.length > 60) undo.shift(); };
export function undoLast() {
  const prev = undo.pop();
  if (!prev) return toast('Nothing to undo');
  const p = JSON.parse(prev);
  if (S.runId && isCrew()) {
    const pos = Object.fromEntries(Object.entries(p.pos).filter(([id]) => S.snap?.nodes?.[id]));
    set({ pos: { ...S.pos, ...pos } });
    settleMove(Object.keys(pos));
    return;
  }
  set(S.runId ? { drafts: p.drafts, pos: { ...S.pos, ...p.pos } } : p);
}
// In compose mode the flow's own tasks are drafts too.
function editTask(id, fn) {
  if (S.drafts[id]) return set({ drafts: { ...S.drafts, [id]: fn({ ...S.drafts[id] }) } });
  if (!S.runId) return set({ flow: { ...S.flow, tasks: S.flow.tasks.map((t) => (t.id === id ? fn({ ...t }) : t)) } });
  return null;
}
export function updateDraft(id, patch) { editTask(id, (t) => ({ ...t, ...patch })); }
const ORCH_MODES = ['manual', 'assisted', 'autonomous'];
const ORCH_INT_FIELDS = ['max_nodes', 'max_depth', 'max_review_rounds', 'max_parallel', 'timeout_minutes'];
export function setOrchestration(patch = {}) {
  const prev = S.flow?.orchestration || {};
  const raw = { ...prev, ...(patch || {}) };
  const mode = ORCH_MODES.includes(raw.mode) ? raw.mode : 'manual';
  const next = { mode };
  let hasGuardrails = false;
  for (const key of ORCH_INT_FIELDS) {
    const v = raw[key];
    if (v === '' || v == null || typeof v === 'boolean') continue;
    const n = typeof v === 'number' ? v : Number(String(v).trim());
    if (Number.isFinite(n) && Math.floor(n) > 0) {
      next[key] = Math.floor(n);
      hasGuardrails = true;
    }
  }
  const rawHuskies = Array.isArray(raw.allowed_huskies)
    ? raw.allowed_huskies
    : (typeof raw.allowed_huskies === 'string' ? raw.allowed_huskies.split(',') : []);
  const allowed = [...new Set(rawHuskies.map((h) => (typeof h === 'string' ? h.trim() : '')).filter(Boolean))];
  if (allowed.length) {
    next.allowed_huskies = allowed;
    hasGuardrails = true;
  }
  const flow = { ...S.flow };
  if (mode === 'manual' && !hasGuardrails) {
    delete flow.orchestration;
  } else {
    flow.orchestration = next;
  }
  set({ flow });
}
const FAILOVER_MODES = ['ask', 'auto', 'off'];
export function setFailover(patch = {}) {
  if (S.runId) return;
  const prev = S.flow?.failover || {};
  const raw = { ...prev, ...(patch || {}) };
  const mode = FAILOVER_MODES.includes(raw.mode) ? raw.mode : 'ask';
  const next = { ...raw, mode };
  if (Array.isArray(raw.to)) {
    const clean = raw.to.map((x) => (typeof x === 'string' ? x.trim() : x)).filter(Boolean);
    if (clean.length) next.to = clean;
    else delete next.to;
  } else {
    delete next.to;
  }
  if (raw.max_handoffs === '' || raw.max_handoffs == null) {
    delete next.max_handoffs;
  } else {
    const n = Number(raw.max_handoffs);
    if (Number.isInteger(n) && n >= 0) next.max_handoffs = n;
    else delete next.max_handoffs;
  }
  const nextFlow = { ...S.flow };
  const hasExtra = Object.keys(next).some((k) => !['mode', 'to', 'max_handoffs'].includes(k));
  if (mode === 'ask' && !next.to?.length && next.max_handoffs == null && !hasExtra) delete nextFlow.failover;
  else nextFlow.failover = next;
  set({ flow: nextFlow });
}
const isLocal = (id) => !!S.drafts[id] || !S.runId;

export function addNode({ harness, model, husky, x, y, from, depends_on, id }) {
  const all = nodes();
  const short = model ? model.split('/').pop().split(/[-:]/)[0] : '';
  const base = husky?.name || (short ? `${harness}-${short}` : harness);
  if (isCrew()) {
    if (husky?.view) return toast('Compare and Derby require a pipeline', 'warn');
    const slug = (base || 'member').toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^[-_]+/, '').slice(0, 35);
    const name = uniqueId(validMemberId(slug) ? slug : 'member', new Set(all.map(n => n.id)));
    const fields = { id: name, harness, model, in: '', role: husky?.description || '', read_only: false };
    if (Number.isFinite(x) && Number.isFinite(y)) {
      x = Math.round(x / 10) * 10;
      fields.pos = { x, y: freeSpot(all, x, Math.round(y / 10) * 10) };
    }
    set({ crewMemberError: null, crewMember: husky ? applyHusky(fields, husky) : fields });
    return;
  }
  remember();
  const nid = id || uniqueId(base, new Set(all.map((n) => n.id)));
  y = freeSpot(all, x, y);
  const fields = { id: nid, harness, model: model || null, in: '', depends_on: depends_on ?? (from ? [from] : []), x, y, born: Date.now() };
  const task = husky ? applyHusky(fields, husky) : fields;
  const cwd = S.settings?.default_cwd;
  if (cwd && task.cwd == null) task.cwd = cwd;
  if (S.runId) set({ drafts: { ...S.drafts, [nid]: task } });
  else set({ flow: { ...S.flow, tasks: [...S.flow.tasks, { ...task }] }, pos: { ...S.pos, [nid]: { x, y } } });
  set({ sel: [nid], right: 'node' });
  return nid;
}
export async function connect(from, to) {
  if (edges().some(([a, b]) => a === from && b === to)) return 'Already connected';
  if (wouldCycle(edges(), from, to)) return from === to ? 'A node cannot feed itself' : 'That wire would close a cycle';
  if (isLocal(to)) { remember(); editTask(to, (t) => ({ ...t, depends_on: [...(t.depends_on || []), from], newEdge: { from, at: Date.now() } })); return null; }
  if (S.drafts[from]) { remember(); editTask(from, (t) => ({ ...t, feeds: [...(t.feeds || []), to] })); return null; }
  return patch({ wire: [[from, to]] });
}
export async function disconnect(from, to) {
  if (isLocal(to)) { remember(); return editTask(to, (t) => ({ ...t, depends_on: (t.depends_on || []).filter((d) => d !== from) })); }
  if (S.drafts[from]) { remember(); return editTask(from, (t) => ({ ...t, feeds: (t.feeds || []).filter((d) => d !== to) })); }
  const err = await patch({ unwire: [[from, to]] });
  if (err) toast(err, 'error');
}
export function moveNodes(ids, dx, dy, first) {
  if (first) remember();
  const pos = { ...S.pos }, drafts = { ...S.drafts };
  for (const id of ids) {
    if (drafts[id]) drafts[id] = { ...drafts[id], x: drafts[id].x + dx, y: drafts[id].y + dy };
    else if (pos[id]) pos[id] = { x: pos[id].x + dx, y: pos[id].y + dy };
  }
  set({ pos, drafts });
}
let posT;
export function settleMove(ids) {
  const snap = (v) => Math.round(v / 10) * 10;
  const pos = { ...S.pos }, drafts = { ...S.drafts };
  for (const id of ids) {
    if (drafts[id]) drafts[id] = { ...drafts[id], x: snap(drafts[id].x), y: snap(drafts[id].y) };
    else if (pos[id]) pos[id] = { x: snap(pos[id].x), y: snap(pos[id].y) };
  }
  set({ pos, drafts });
  const remote = ids.filter((id) => S.runId && !S.drafts[id]);
  if (remote.length && isCrew()) {
    // A subsequent drag on another member must not cancel this position.
    patch({ pos: Object.fromEntries(remote.map(id => [id, pos[id]])) }).then(error => {
      if (error) toast(error, 'error');
    });
    return;
  }
  if (remote.length) {
    clearTimeout(posT);
    const run = S.runId;
    posT = setTimeout(() => S.runId === run && patch({ pos: Object.fromEntries(remote.map((id) => [id, S.pos[id]])) }, true), 400);
  }
}
export async function removeSelected() {
  if (S.selEdge) { const [a, b] = S.selEdge; set({ selEdge: null }); await disconnect(a, b); return; }
  const ids = S.sel;
  if (!ids.length) return;
  const local = ids.filter(isLocal), remote = ids.filter((id) => !isLocal(id));
  if (local.length) {
    remember();
    const drop = (t) => ({ ...t, depends_on: (t.depends_on || []).filter((d) => !local.includes(d)), feeds: (t.feeds || []).filter((d) => !local.includes(d)) });
    const drafts = Object.fromEntries(Object.entries(S.drafts).filter(([k]) => !local.includes(k)).map(([k, v]) => [k, drop(v)]));
    set(S.runId ? { drafts } : { drafts, flow: { ...S.flow, tasks: S.flow.tasks.filter((t) => !local.includes(t.id)).map(drop) } });
  }
  set({ sel: [] });
  if (isCrew()) showCrewChat();
  if (remote.length) {
    const err = await patch({ remove: remote });
    if (err) return toast(err, 'error');
  }
  toast(`Removed ${ids.join(', ')}${remote.length ? '' : ' · ⌘Z to undo'}`);
}
export function duplicate(id) {
  const n = byId(id);
  return addNode({ harness: n.harness, model: n.model, x: n.x + 30, y: n.y + STEP_Y });
}

// ── run control ────────────────────────────────────────────────────────────
// Control responses embed the legacy full RunState: it has no compact detail
// versions or stream instance, so applying it would silently downgrade the
// browser projection and strand lazy-detail cursors. The compact SSE frame is
// the authoritative follow-up state for every control mutation.
async function runAction(runId, action, body) {
  await api(`/api/runs/${enc(runId)}/${action}`, body);
}
async function patch(body, quiet) {
  const runId = S.runId;
  try {
    await runAction(runId, 'patch', body);
    await fetchRunFlow(runId);
    return null;
  } catch (e) {
    if (!quiet) return e.message;
    return null;
  }
}
// Launch the drafts: into the open run, or as a new run (compose mode).
export async function runDrafts(only) {
  if (isCrew()) return;
  if (!S.runId) return bootCompose(only);
  const ids = only ? [only] : Object.keys(S.drafts);
  if (!ids.length) return;
  const empty = ids.filter((id) => !S.drafts[id].in?.trim() && !S.drafts[id].depends_on?.length);
  if (empty.length) { focusNode(empty[0]); return toast(`Write a brief for ${empty.join(', ')} first`, 'warn'); }
  const add = ids.map((id) => serverTask(S.drafts[id]));
  const wire = ids.flatMap((id) => (S.drafts[id].feeds || []).map((f) => [id, f]));
  const pos = Object.fromEntries(ids.map((id) => [id, { x: S.drafts[id].x, y: S.drafts[id].y }]));
  const err = await patch({ add, wire });
  if (err) return showLaunchError(err, add);
  const drafts = { ...S.drafts };
  ids.forEach((id) => delete drafts[id]);
  set({ drafts, pos: { ...S.pos, ...pos } });
  toast(`Launched ${ids.join(', ')}`);
}
async function bootCompose(only) {
  const tasks = S.flow.tasks.map((t) => serverTask({ ...t, ...S.pos[t.id] }));
  if (!tasks.length) return toast('Drop a model from Fleet onto the canvas first', 'warn');
  const empty = tasks.filter((t) => !t.in.trim() && !t.depends_on?.length);
  if (empty.length) { focusNode(empty[0].id); return toast(`Write a brief for ${empty.map((t) => t.id).join(', ')} first`, 'warn'); }
  try {
    const { run_id } = await api('/api/flows/boot', { flow: { ...S.flow, tasks }, name: S.flow.name, focus: only || undefined });
    toast(`Started ${run_id}`);
    await refreshRuns();
    openRun(run_id);
  } catch (e) { showLaunchError(e.message, tasks); }
}
function showLaunchError(error, tasks) {
  try { error = JSON.parse(error).error ?? error; } catch { /* plain error body */ }
  const missing = tasks.find((task) => task.husky && error.includes(`task '${task.id}': husky '${task.husky}' has no harness`));
  if (missing) {
    focusNode(missing.id);
    if (S.narrow) import('./phone.js').then(({ openPhoneNode }) => openPhoneNode(missing.id));
  }
  toast(error, 'error');
}
export async function savePipeline() {
  const tasks = (S.runId ? S.flow.tasks : S.flow.tasks).map((t) => serverTask({ ...t, ...S.pos[t.id] }));
  try {
    const r = await api('/api/flows/save', { flow: { ...S.flow, tasks }, name: S.flow.name });
    toast(`Saved ${r.path}`);
    refreshPipelines();
  } catch (e) { showLaunchError(e.message, tasks); }
}
export async function saveTeamTemplate({
  runId = S.runId,
  name,
  overwrite = false,
  promptFn = typeof prompt === 'function' ? prompt : null,
  confirmFn = typeof confirm === 'function' ? confirm : null,
} = {}) {
  if (!runId) return { ok: false, error: 'No active crew run' };
  const defaultName = S.flow?.name || S.snap?.flow_name || runId;
  let chosen = name;
  if (chosen === undefined) {
    if (!promptFn) return { ok: false, cancelled: true };
    const entered = promptFn('Save as team template:', defaultName);
    if (entered == null) return { ok: false, cancelled: true };
    chosen = entered.trim() || defaultName;
  }
  const submit = (ov) => api(`/api/runs/${enc(runId)}/crew/save`, { name: chosen, overwrite: ov });
  try {
    const r = await submit(!!overwrite);
    toast(`Saved team template ${r.path}`);
    await refreshPipelines();
    return { ok: true, path: r.path, overwritten: !!overwrite };
  } catch (e) {
    if (e?.status === 409 && !overwrite) {
      const ok = confirmFn ? confirmFn(`Team template "${chosen}" already exists. Overwrite it?`) : false;
      if (!ok) return { ok: false, cancelled: true, conflict: true };
      try {
        const r = await submit(true);
        toast(`Saved team template ${r.path}`);
        await refreshPipelines();
        return { ok: true, path: r.path, overwritten: true };
      } catch (e2) {
        fail(e2);
        return { ok: false, error: e2?.message || String(e2) };
      }
    }
    fail(e);
    return { ok: false, error: e?.message || String(e) };
  }
}
export async function rerun(id, task, mode = 'restart') {
  const runId = S.runId;
  try {
    await runAction(runId, 'rerun', { node: id, task: task ? serverTask(task) : undefined, mode });
    await fetchRunFlow(runId);
    toast(mode === 'continue' ? `${id}: continuing with handoff` : `${id}: rerunning`);
    return true;
  } catch (e) { fail(e); return false; }
}
export async function updatePendingNode(id, task) {
  const runId = S.runId;
  try {
    await runAction(runId, 'update-node', { node: id, task: serverTask(task) });
    await fetchRunFlow(runId);
    toast(isCrew() ? `@${id} updated` : `${id}: changes applied`);
    return true;
  } catch (e) { fail(e); return false; }
}
export async function unblockNode(id, without) {
  const runId = S.runId;
  try {
    await runAction(runId, 'unblock', { node: id, without });
    await fetchRunFlow(runId);
    toast(`${id}: unblocked without ${without.join(', ')}`);
    return { ok: true };
  } catch (e) {
    fail(e);
    return { ok: false, error: e?.message || String(e) };
  }
}
export async function decideFailover(actionId, kind, body = {}) {
  const runId = S.runId;
  if (!runId || !actionId) return { ok: false, error: 'No active run' };
  const key = `${runId}:${actionId}`;
  if (failoverInFlight.has(key)) return { ok: false, duplicate: true };
  failoverInFlight.add(key);
  const setOp = (op) => {
    if (S.runId !== runId) return;
    set({ failoverOps: { ...S.failoverOps, [key]: op } });
  };
  setOp({ busy: true, error: null, resolved: false });
  try {
    const endpoint = kind === 'reject' ? 'reject' : 'approve';
    await api(`/api/runs/${enc(runId)}/actions/${enc(actionId)}/${endpoint}`, body);
    // Keep locked until the authoritative compact SSE frame closes the action;
    // never overwrite compact state with the legacy snapshot in the HTTP body.
    setOp({ busy: true, error: null, resolved: true });
    toast(kind === 'reject' ? 'Failover declined' : 'Failover decision accepted');
    return { ok: true };
  } catch (e) {
    failoverInFlight.delete(key);
    const status = e?.status || 0;
    const msg = e?.message || String(e);
    const maybeResolved = status === 409
      || (status === 400 && /no pending action|not found/i.test(msg))
      || status === 403
      || status >= 500
      || status === 0;
    if (maybeResolved) {
      try {
        const list = await api(`/api/runs/${enc(runId)}/actions`);
        const match = Array.isArray(list) ? list.find((a) => a.id === actionId) : null;
        if (!match || match.status !== 'pending') {
          setOp({ busy: false, error: 'Decision already resolved', resolved: true });
          toast('Decision already resolved', 'warn');
          return { ok: false, resolved: true, error: 'Decision already resolved' };
        }
      } catch { /* fall through and show original error */ }
    }
    setOp({ busy: false, error: msg, resolved: false });
    toast(msg, 'error');
    return { ok: false, status, error: msg };
  }
}
export async function approveAction(actionId, body = {}) {
  try {
    await api(`/api/runs/${enc(S.runId)}/actions/${enc(actionId)}/approve`, body);
    // The urgent compact SSE frame is the authoritative follow-up state. The
    // legacy action response embeds a full RunState without compact detail
    // versions; applying it here could overwrite a newer compact frame.
    toast(`Approved ${actionId}`);
    return true;
  } catch (e) { fail(e); return false; }
}
export async function rejectAction(actionId, reason) {
  try {
    await api(`/api/runs/${enc(S.runId)}/actions/${enc(actionId)}/reject`, reason ? { reason } : {});
    // See approveAction: do not regress compact state with the legacy embedded snapshot.
    toast(`Rejected ${actionId}`);
    return true;
  } catch (e) { fail(e); return false; }
}
export async function rerunStale() {
  try { await runAction(S.runId, 'rerun-stale', {}); toast('Rerunning stale nodes'); } catch (e) { fail(e); }
}
// Stop the whole run (no arg) or one node. The server kills the child
// process group; the node settles `stopped` and keeps its session.
export async function stopRun(node) {
  try {
    await runAction(S.runId, 'stop', node ? { node } : {});
    toast(node ? `Stopping ${node}` : 'Stopping the run');
  } catch (e) { fail(e); }
}
export async function answer(id, text, qid) {
  try { await api(`/api/runs/${enc(S.runId)}/answer`, { node: id, text, question_id: qid }); toast(`Answer sent to ${id}`); return true; } catch (e) { fail(e); return false; }
}
export async function steer(id, text) {
  const n = S.snap?.nodes?.[id];
  const open = n?.questions?.find((q) => !q.closed && q.answer == null);
  if (open) return answer(id, text, open.id);
  try { await runAction(S.runId, 'steer', { node: id, text }); return true; } catch (e) { fail(e); return false; }
}
export async function retryOn(id, harness, model, mode = 'restart') {
  const task = { ...S.flow.tasks.find((t) => t.id === id), harness, model };
  return rerun(id, task, mode);
}

// ── planner (chat with the supermodel) ─────────────────────────────────────
let chatEs = null;
const canvasGraph = () => isCrew() ? blankFlow() : ({ ...S.flow, tasks: nodes().map((n) => serverTask({ ...n.task, x: n.x, y: n.y })) });
export async function plannerSend(text, harness, model) {
  try {
    if (!S.chat) {
      const { run_id } = await api('/api/chats', { harness, model, prompt: text, graph: canvasGraph(), attached_run: isCrew() ? undefined : S.runId || undefined });
      openChat(run_id);
    } else {
      const chat = plannerNode();
      const action = chat?.status === 'waiting' ? 'answer' : 'steer';
      await api(`/api/runs/${enc(S.chat)}/${action}`, { node: 'chat', text, graph: canvasGraph(), attached_run: isCrew() ? undefined : S.runId || undefined });
    }
    return true;
  } catch (e) { fail(e); return false; }
}
export function repairProposal(p) {
  const current = plannerNode()?.proposal;
  if (!S.chat || !current || current.hash !== p.hash || current.valid || current.status !== 'proposed') return false;
  const errors = current.errors?.length ? current.errors : ['The graph did not pass validation.'];
  return plannerSend([
    'Please fix the validation errors below and return the full corrected graph in one zori-flow block.',
    'Preserve operator edits from the current canvas. Leave saving and running to the operator.',
    '',
    ...errors.map((error) => '- ' + error),
  ].join('\n'));
}
let chatGeneration = 0;
export function openChat(id) {
  if (chatEs) chatEs.close();
  chatEs = null;
  const generation = ++chatGeneration;
  set({ chat: id, chatSnap: null, proposalEdits: null, right: isCrew() ? 'crew-chat' : 'planner' });
  if (!id) return;
  const stream = new EventSource(`/api/runs/${enc(id)}/ui-events`);
  chatEs = stream;
  stream.addEventListener('run', (ev) => {
    if (S.chat !== id || generation !== chatGeneration) return;
    const snap = JSON.parse(ev.data);
    if (snap.rev != null && snap.rev === S.chatSnap?.rev) return;
    set({ chatSnap: snap });
    if (plannerVisible()) ensureNodeDetail(id, 'chat');
  });
  stream.onerror = () => {
    if (S.auth?.enabled) {
      checkAuth().then((st) => {
        if (st.enabled && !st.authenticated) handleUnauthorized('Session expired — sign in again.');
      });
    }
  };
}
function plannerVisible() {
  return S.narrow ? S.m?.tab === 'planner' : S.right === 'planner';
}
function syncChatDetailVisibility() {
  // The compact chat stream stays open while the panel is hidden: it is the
  // lightweight proposal/status indicator. Heavy transcript detail is loaded
  // only while the planner is actually visible.
  if (S.chat && plannerVisible()) ensureNodeDetail(S.chat, 'chat');
}
export function showPlanner() {
  set({ right: 'planner', focusCanvas: false });
}
function patchLocalProposal(p, patch) {
  const chat = S.chatSnap?.nodes?.chat;
  const key = detailKey(S.chat, 'chat');
  const detail = S.details?.[key];
  let details = S.details;
  let chatSnap = S.chatSnap;
  const compactProposal = chat?.proposal_meta || chat?.proposal;
  if (compactProposal && (!p?.hash || compactProposal.hash === p.hash)) {
    const proposal = { ...compactProposal, ...patch };
    const key = chat.proposal_meta ? 'proposal_meta' : 'proposal';
    chatSnap = { ...S.chatSnap, nodes: { ...S.chatSnap.nodes, chat: { ...chat, [key]: proposal } } };
  }
  if (detail?.proposal && (!p?.hash || detail.proposal.hash === p.hash)) {
    details = { ...S.details, [key]: { ...detail, proposal: { ...detail.proposal, ...patch } } };
  }
  if (details !== S.details || chatSnap !== S.chatSnap) set({ chatSnap, details });
}
function setLocalProposalStatus(p, status) {
  patchLocalProposal(p, { status });
}
function markProposalPlaced(p) {
  if (!S.chat || !p?.hash || p.status !== 'proposed') return;
  patchLocalProposal(p, { placed_at: now() });
  api(`/api/runs/${enc(S.chat)}/place-proposal`, { node: 'chat', hash: p.hash }).catch(fail);
}
// Local per-node harness/model overrides edited inline in a PlannerProposal
// card. Keyed by proposal hash so a newer proposal never inherits edits from
// an earlier one, and never mutates the server-delivered proposal object.
export function applyProposalOverrides(p, overrides, harnesses = []) {
  if (!p || !overrides || !Object.keys(overrides).length) return p;
  const patchTask = (t) => {
    const ov = t?.id ? overrides[t.id] : null;
    if (!ov) return t;
    const harness = ov.harness || t.harness;
    const hInfo = harnesses.find((x) => x.id === harness);
    const supportsModel = hInfo ? hInfo.supports_model !== false : true;
    const next = { ...t, harness };
    if (!supportsModel || !ov.model) delete next.model;
    else next.model = ov.model;
    if (harness !== t.harness && next.permission_mode) {
      const modes = hInfo?.permission_modes || [];
      if (!modes.some((m) => m.id === next.permission_mode)) delete next.permission_mode;
    }
    return next;
  };
  return {
    ...p,
    ...(p.spec ? { spec: { ...p.spec, tasks: (p.spec.tasks || []).map(patchTask) } } : {}),
    ...(Array.isArray(p.preview) ? { preview: p.preview.map(patchTask) } : {}),
  };
}
export function effectiveProposal(p, s = S) {
  if (!p?.hash || s.proposalEdits?.hash !== p.hash) return p;
  return applyProposalOverrides(p, s.proposalEdits.nodes, s.harnesses || []);
}
export function setProposalNodeOverride(hash, nodeId, harness, model) {
  if (!hash || !nodeId || !harness) return;
  const hInfo = (S.harnesses || []).find((x) => x.id === harness);
  const cleanModel = hInfo?.supports_model === false ? null : (model || null);
  const prev = S.proposalEdits?.hash === hash ? S.proposalEdits.nodes : {};
  set({
    proposalEdits: {
      hash,
      nodes: { ...prev, [nodeId]: { harness, model: cleanModel } },
    },
  });
}
export function clearProposalOverrides(hash = null) {
  if (!S.proposalEdits) return;
  if (hash && S.proposalEdits.hash !== hash) return;
  set({ proposalEdits: null });
}

// Put a proposal on the canvas as drafts: new nodes only, keeping what is
// already there (a live run stays as it is, its new nodes wait for Run).
export function applyProposal(p) {
  const resolved = effectiveProposal(p);
  const spec = resolved?.spec;
  if (!spec?.tasks) return;
  if (isCrew()) newCanvas();
  remember();
  const existing = Object.fromEntries(nodes().map((n) => [n.id, n]));
  const have = new Set(Object.keys(existing));
  const defaultCwd = S.settings?.default_cwd;
  const fresh = spec.tasks.filter((t) => !have.has(t.id));
  if (!S.runId && !S.flow.tasks.length) {
    const tasks = spec.tasks.map((t) => proposedTask(t, defaultCwd, null));
    set({ flow: { ...spec, tasks: tasks.map((t) => ({ ...t, born: Date.now() })) }, pos: layout(tasks) });
  } else {
    const all = [...nodes().map((n) => ({ id: n.id, depends_on: n.depends_on, pos: { x: n.x, y: n.y } })), ...fresh];
    const pos = layout(all);
    fresh.forEach((t) => {
      const feeds = spec.tasks.filter((u) => have.has(u.id) && (u.depends_on || []).includes(t.id)).map((u) => u.id);
      const task = proposedTask(t, defaultCwd, null);
      Object.assign(task, { depends_on: task.depends_on || [], feeds, x: pos[t.id].x, y: pos[t.id].y, born: Date.now() });
      if (S.runId) set({ drafts: { ...S.drafts, [t.id]: task } });
      else set({ flow: { ...S.flow, tasks: [...S.flow.tasks, task] }, pos: { ...S.pos, [t.id]: pos[t.id] } });
      if (!S.runId && feeds.length) set({ flow: { ...S.flow, tasks: S.flow.tasks.map((u) => feeds.includes(u.id)
        ? { ...u, depends_on: [...new Set([...(u.depends_on || []), t.id])] } : u) } });
    });
    setTimeout(() => import('./canvas.js').then((c) => c.fitView()), 80);
  }
  toast(fresh.length ? `Placed ${fresh.length} node${fresh.length > 1 ? 's' : ''} — Run when ready` : 'Nothing new in the proposal');
  markProposalPlaced(p);
}
export async function rejectProposal(p) {
  if (!S.chat) return;
  try {
    await api(`/api/runs/${enc(S.chat)}/reject-proposal`, { node: 'chat' });
    setLocalProposalStatus(p, 'rejected');
    clearProposalOverrides(p?.hash);
    toast('Planner proposal rejected');
  } catch (e) { fail(e); }
}
export async function runProposal(p, onOpenRun = openRun) {
  const resolved = effectiveProposal(p);
  try {
    const r = await api(`/api/runs/${enc(S.chat)}/run-proposal`, { node: 'chat', hash: resolved.hash, flow: { ...resolved.spec, tasks: resolved.spec.tasks.map((t) => serverTask(proposedTask(t, S.settings?.default_cwd, null))) } });
    clearProposalOverrides(p?.hash);
    toast(`Started ${r.run_id}`);
    await refreshRuns();
    onOpenRun(r.run_id);
  } catch (e) { fail(e); }
}
