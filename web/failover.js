// Failover UI & pure fault-tolerance helpers (ADR D20 §6).
// Pure helpers are DOM-free so unit tests can verify formatting, candidate
// filtering, blocker resolution and policy normalization directly.
import { html, useEffect, useRef, useState } from './vendor/preact-htm.js';
import { S, decideFailover, rerun, setFailover, unblockNode } from './store.js';
import { Icon } from './icons.js';
import { useSheetFocus } from './node-transcript.js';

export const FAILURE_CLASS_LABELS = {
  provider_quota: 'Quota',
  provider_account: 'Provider account',
  content_policy: 'Content policy',
  config: 'Configuration',
  workspace: 'Workspace',
  timeout: 'Timeout',
  transient: 'Transient',
  crash: 'Crash',
  incomplete: 'Incomplete',
  stopped: 'Stopped',
};

export function failureClassLabel(cls) {
  if (!cls) return '';
  return FAILURE_CLASS_LABELS[cls] || String(cls);
}

export function failoverVerdictLabel(verdict) {
  if (verdict === 'failover-rejected') return 'Failover declined';
  if (verdict === 'failover-timeout') return 'Failover decision expired';
  return null;
}

// Split a candidate string on the FIRST `/` only, preserving model ids that
// contain slashes (e.g. `opencode/zai-coding-plan/glm-5.1`).
export function splitCandidate(raw) {
  if (raw && typeof raw === 'object') {
    return {
      harness: String(raw.harness || ''),
      model: raw.model ? String(raw.model) : null,
    };
  }
  const s = String(raw || '').trim();
  const idx = s.indexOf('/');
  if (idx < 0) return { harness: s, model: null };
  return { harness: s.slice(0, idx), model: s.slice(idx + 1) || null };
}

export function candidateToString(raw) {
  if (raw && typeof raw === 'object') {
    const h = String(raw.harness || '').trim();
    const m = raw.model ? String(raw.model).trim() : '';
    return m ? `${h}/${m}` : h;
  }
  return String(raw || '').trim();
}

export function formatPair(harness, model) {
  const h = harness || 'unknown';
  return model ? `${h} · ${model}` : `${h} · Default model`;
}

export function formatCandidateLabel(raw) {
  const { harness, model } = splitCandidate(raw);
  return formatPair(harness, model);
}

export function formatLocalDateTime(unixSecs) {
  if (!Number.isFinite(unixSecs) || unixSecs <= 0) return '';
  try {
    return new Intl.DateTimeFormat(undefined, {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      timeZoneName: 'short',
    }).format(new Date(unixSecs * 1000));
  } catch {
    return new Date(unixSecs * 1000).toLocaleString();
  }
}

export function retryAfterText(unixSecs, nowMs = Date.now()) {
  if (!Number.isFinite(unixSecs) || unixSecs <= 0) return null;
  if (unixSecs * 1000 <= nowMs) return 'Expected reset time has passed';
  return `Expected provider reset ${formatLocalDateTime(unixSecs)}`;
}

export function decisionExpiresText(createdAt, timeoutSecs) {
  if (!Number.isFinite(timeoutSecs) || timeoutSecs <= 0 || !Number.isFinite(createdAt)) return null;
  return `Decision expires ${formatLocalDateTime(createdAt + timeoutSecs)}`;
}

export function openFailoverForNode(snap, nodeId) {
  if (!snap || !nodeId) return null;
  return (snap.pending_actions || []).find(
    (a) => a && a.kind === 'failover' && a.status === 'pending' && a.node === nodeId,
  ) || null;
}

export function isFailoverWaiting(snap, node) {
  return !!node && node.status === 'waiting' && !!openFailoverForNode(snap, node.id);
}

// Walk active `depends_on` through Pending nodes (skipping `allow_missing` and
// already-Done producers) to find upstream nodes parked in failover waiting.
export function pendingFailoverBlockers(nodeId, allNodes, snap) {
  const byId = new Map((allNodes || []).map((n) => [n.id, n]));
  const root = byId.get(nodeId);
  if (!root || root.status !== 'pending' || !snap) return [];
  const found = [];
  const seen = new Set([nodeId]);
  const walk = (node) => {
    const allowed = new Set(node.task?.allow_missing || node.allow_missing || []);
    for (const depId of node.depends_on || node.task?.depends_on || []) {
      if (allowed.has(depId) || seen.has(depId)) continue;
      seen.add(depId);
      const dep = byId.get(depId);
      if (!dep || dep.status === 'done') continue;
      if (isFailoverWaiting(snap, dep)) {
        found.push(dep.id);
      } else if (dep.status === 'pending') {
        walk(dep);
      }
    }
  };
  walk(root);
  return found;
}

export function formatPendingFailoverLabel(blockers, compact = false) {
  if (!blockers?.length) return '';
  if (compact && blockers.length > 1) {
    return `Waiting for failover on ${blockers[0]} +${blockers.length - 1}`;
  }
  return `Waiting for failover on ${blockers.join(', ')}`;
}

// Direct terminal non-done dependencies blocking a Skipped node.
export function skippedBlockers(node, allNodes) {
  if (!node || node.status !== 'skipped') return [];
  const byId = new Map((allNodes || []).map((n) => [n.id, n]));
  const allowed = new Set(node.task?.allow_missing || node.allow_missing || []);
  const deps = node.depends_on || node.task?.depends_on || [];
  const out = [];
  for (const depId of deps) {
    if (allowed.has(depId)) continue;
    const dep = byId.get(depId);
    if (!dep) continue;
    if (['failed', 'stopped', 'skipped'].includes(dep.status)) {
      out.push({
        id: dep.id,
        status: dep.status,
        failure: dep.metrics?.last_failure || null,
        verdict: dep.metrics?.verdict || null,
      });
    }
  }
  return out;
}

export function formatSkippedReason(blockers) {
  if (!blockers?.length) return null;
  const first = blockers[0];
  const cls = failureClassLabel(first.failure?.class);
  const verb = first.status === 'skipped' ? 'was skipped' : first.status;
  const base = `Skipped because ${first.id} ${verb}${cls ? ` · ${cls}` : ''}`;
  return blockers.length > 1 ? `${base} (+${blockers.length - 1} more)` : base;
}

// Filter saved Fleet pairs eligible as explicit failover/continue targets:
// agent harnesses supporting per-run models, excluding failed/offered pairs.
// Fail closed while the harness catalog has not loaded yet so non-agent
// harnesses are never offered before capability metadata is known.
export function eligibleFleetPairs({ fleet = [], harnesses = [], excludePairs = [], query = '' } = {}) {
  const excluded = new Set((excludePairs || []).map(candidateToString).filter(Boolean));
  const byHarness = new Map((harnesses || []).map((h) => [h.id, h]));
  if (byHarness.size === 0) {
    return {
      pairs: [],
      totalEligible: 0,
      loadingCatalog: true,
      emptyReason: 'Loading harness catalog…',
    };
  }
  const needle = String(query || '').trim().toLowerCase();
  const seen = new Set();
  const eligible = [];
  let totalValid = 0;

  for (const item of fleet || []) {
    const harness = String(item?.harness || '').trim();
    const model = String(item?.model || '').trim();
    if (!harness || !model) continue;
    const h = byHarness.get(harness);
    if (!h || !h.is_agent || !h.supports_model) continue;
    const candidate = `${harness}/${model}`;
    if (seen.has(candidate)) continue;
    seen.add(candidate);
    totalValid++;
    if (excluded.has(candidate)) continue;
    eligible.push({ harness, model, candidate, label: formatPair(harness, model) });
  }

  const filtered = needle
    ? eligible.filter((p) => `${p.harness} ${p.model} ${p.candidate}`.toLowerCase().includes(needle))
    : eligible;

  let emptyReason = null;
  if (!filtered.length) {
    if (needle && eligible.length) emptyReason = `No Fleet pairs match "${query.trim()}".`;
    else if (totalValid > 0 && !eligible.length) emptyReason = 'All eligible Fleet pairs are already listed or excluded.';
    else emptyReason = 'No eligible agent pairs in Fleet. Add models in Fleet first.';
  }

  return { pairs: filtered, totalEligible: eligible.length, loadingCatalog: false, emptyReason };
}

export function effectiveFailoverSummary(s) {
  const flow = s?.flow || {};
  const raw = flow.failover || null;
  const mode = ['ask', 'auto', 'off'].includes(raw?.mode) ? raw.mode : 'ask';
  const to = Array.isArray(raw?.to) ? raw.to.map(candidateToString).filter(Boolean) : [];
  const maxHandoffs = Number.isInteger(raw?.max_handoffs) && raw.max_handoffs >= 0 ? raw.max_handoffs : 2;
  const taskOverrideCount = (flow.tasks || []).filter((t) => t?.failover != null).length;
  return {
    mode,
    to,
    maxHandoffs,
    hasExplicitMax: raw?.max_handoffs != null,
    isAutoWithoutCandidates: mode === 'auto' && to.length === 0,
    taskOverrideCount,
  };
}

function FleetPairPickerDialog({
  onClose,
  returnFocus = null,
  title = 'Choose another pair',
  subtitle = null,
  excludePairs = [],
  busy = false,
  error = null,
  onConfirm,
  phone = false,
}) {
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState(null);
  const [localError, setLocalError] = useState(null);
  const firstRef = useRef();
  const rootRef = useSheetFocus(firstRef, onClose, returnFocus);

  const { pairs, emptyReason } = eligibleFleetPairs({
    fleet: S.fleet,
    harnesses: S.harnesses,
    excludePairs,
    query,
  });
  const activePair = pairs.find((p) => p.candidate === selected) || null;
  const shownError = localError || error;

  const confirm = async () => {
    if (!activePair || busy) return;
    setLocalError(null);
    const res = await onConfirm(activePair);
    if (res?.ok) {
      onClose();
    } else if (res?.error) {
      setLocalError(res.error);
    }
  };

  return html`<div class=${'ph-sheet-scrim fo-picker-scrim' + (phone ? ' is-phone' : '')}
    onClick=${(e) => { e.stopPropagation(); if (!busy) onClose(); }}>
    <div class=${'ph-sheet fo-picker' + (phone ? ' is-phone' : '')} ref=${rootRef} role="dialog" aria-modal="true"
      aria-label=${title} onClick=${(e) => e.stopPropagation()} onKeyDown=${(e) => e.stopPropagation()}>
      <div class="fo-picker-head">
        <strong>${title}</strong>
        <button type="button" class="ib" aria-label="Close" disabled=${busy} onClick=${onClose}><${Icon} n="x" s=${18} /></button>
      </div>
      ${subtitle && html`<div class="fo-picker-sub">${subtitle}</div>`}
      <div class="fo-picker-search">
        <${Icon} n="search" s=${14} />
        <input ref=${firstRef} type="search" class="inp" aria-label="Filter Fleet pairs"
          placeholder="Search harness or model…" value=${query} disabled=${busy}
          onInput=${(e) => setQuery(e.target.value)} />
      </div>
      <div class="fo-picker-list" role="listbox" aria-label="Eligible Fleet pairs">
        ${pairs.map((p) => {
          const isSel = activePair?.candidate === p.candidate;
          return html`<button type="button" key=${p.candidate} role="option" aria-selected=${isSel}
            class=${'fo-pair-row' + (isSel ? ' selected' : '')} disabled=${busy}
            onClick=${() => { setSelected(p.candidate); setLocalError(null); }}>
            <span class=${'hz hz-' + p.harness}>${p.harness}</span>
            <span class="fo-pair-model">${p.model}</span>
            ${isSel && html`<${Icon} n="check" s=${14} />`}
          </button>`;
        })}
        ${!pairs.length && html`<div class="fo-picker-empty">${emptyReason}</div>`}
      </div>
      ${shownError && html`<div class="fo-error" role="alert">${shownError}</div>`}
      <div class="fo-picker-foot">
        <button type="button" class="btn" disabled=${busy} onClick=${onClose}>Cancel</button>
        <button type="button" class="btn pri fo-confirm" disabled=${busy || !activePair} onClick=${confirm}>
          ${busy ? 'Applying decision…' : activePair ? `Continue on ${activePair.label}` : 'Continue'}
        </button>
      </div>
    </div>
  </div>`;
}

export function FleetPairPicker(props) {
  if (!props.open) return null;
  return html`<${FleetPairPickerDialog} ...${props} />`;
}

function LeaveFailedDialog({ nodeId, busy, error, onCancel, onConfirm, returnFocus }) {
  const firstRef = useRef();
  const rootRef = useSheetFocus(firstRef, onCancel, returnFocus);
  return html`<div class="ph-sheet-scrim fo-confirm-scrim" onClick=${(e) => { e.stopPropagation(); if (!busy) onCancel(); }}>
    <div class="ph-sheet fo-confirm-dialog" ref=${rootRef} role="dialog" aria-modal="true"
      aria-label=${`Leave ${nodeId} failed`} onClick=${(e) => e.stopPropagation()} onKeyDown=${(e) => e.stopPropagation()}>
      <div class="fo-picker-head">
        <strong>Leave ${nodeId} failed?</strong>
        <button type="button" class="ib" aria-label="Close" disabled=${busy} onClick=${onCancel}><${Icon} n="x" s=${18} /></button>
      </div>
      <p class="fo-confirm-body">Marking <b>${nodeId}</b> as failed ends failover recovery. Dependent nodes may transition to <b>Skipped</b>.</p>
      ${error && html`<div class="fo-error" role="alert">${error}</div>`}
      <div class="fo-picker-foot">
        <button type="button" class="btn" ref=${firstRef} disabled=${busy} onClick=${onCancel}>Cancel</button>
        <button type="button" class="btn danger" disabled=${busy} onClick=${onConfirm}>
          ${busy ? 'Applying decision…' : 'Leave failed'}
        </button>
      </div>
    </div>
  </div>`;
}

function LeaveFailedConfirm(props) {
  if (!props.open) return null;
  return html`<${LeaveFailedDialog} ...${props} />`;
}

export function FailoverDecisionCard({
  action,
  node = null,
  runId,
  runName = '',
  surface = 'node',
  phone = false,
  onOpenNode = null,
}) {
  const [pickerOpen, setPickerOpen] = useState(false);
  const [leaveOpen, setLeaveOpen] = useState(false);
  const pickerBtnRef = useRef();
  const leaveBtnRef = useRef();

  // Close local dialogs if the run or action changes.
  useEffect(() => {
    setPickerOpen(false);
    setLeaveOpen(false);
  }, [runId, action?.id]);

  if (!action) return null;
  const opKey = `${runId || ''}:${action.id}`;
  const op = S.failoverOps?.[opKey] || { busy: false, error: null, resolved: false };
  const busy = !!op.busy;
  const f = action.failure || node?.metrics?.last_failure || {};
  const failedHarness = f.harness || node?.harness || 'unknown';
  const failedModel = f.model ?? node?.model ?? null;
  const failedCandidate = failedModel ? `${failedHarness}/${failedModel}` : failedHarness;
  const classLabel = failureClassLabel(f.class);
  const summary = f.summary || action.reason || '';
  const retryText = retryAfterText(f.retry_after);
  const expiresText = decisionExpiresText(action.created_at, action.ask_timeout_secs);
  const candidates = Array.isArray(action.candidates) ? action.candidates.map(candidateToString).filter(Boolean) : [];
  const attempts = action.attempts ?? node?.attempts?.length ?? node?.attempts_count ?? 1;
  const handoffs = action.handoffs ?? node?.metrics?.handoffs ?? 0;
  const maxHandoffs = action.max_handoffs ?? 2;
  const isInbox = surface === 'inbox';
  const stop = (e) => e.stopPropagation();

  const runApprove = async (payload) => decideFailover(action.id, 'approve', payload);
  const runReject = async () => {
    const res = await decideFailover(action.id, 'reject', { reason: 'failover rejected by operator' });
    if (res?.ok) setLeaveOpen(false);
    return res;
  };

  return html`<section class=${'fo-card' + (isInbox ? ' fo-inbox' : ' fo-node') + (phone ? ' is-phone' : '')}
    role="region" aria-label=${isInbox ? `Failover for ${action.node}` : 'Choose how to continue'}
    onClick=${stop}>
    <div class="fo-head">
      <span class="fo-badge"><${Icon} n="branch" s=${13} /> ${isInbox ? `Failover · ${action.node}` : 'Choose how to continue'}</span>
      ${isInbox && runName && html`<span class="fo-run cut">${runName}</span>`}
      ${!isInbox && html`<span class="fo-status-tag">Waiting for failover</span>`}
    </div>

    <div class="fo-diag">
      <div class="fo-diag-top">
        <span class="fo-failed-pair">${formatPair(failedHarness, failedModel)}</span>
        ${classLabel && html`<span class="fo-class-tag">${classLabel}</span>`}
      </div>
      ${summary && html`<div class="fo-summary">${summary}</div>`}
      <div class="fo-meta">
        <span>Attempts ${attempts}</span>
        <span>Handoffs ${handoffs}/${maxHandoffs}</span>
      </div>
      ${retryText && html`<div class="fo-time">${retryText}</div>`}
      ${expiresText && html`<div class="fo-time fo-expires">${expiresText}</div>`}
    </div>

    <div class="fo-note">Starts a fresh session using the existing workspace and artifacts.</div>

    ${busy && html`<div class="fo-busy" role="status"><i class="spin" aria-hidden="true" /> Applying decision…</div>`}
    ${op.error && html`<div class="fo-error" role="alert">${op.error}</div>`}

    <div class="fo-actions">
      ${candidates.map((c) => html`<button type="button" key=${c} class="btn fo-cand" disabled=${busy || op.resolved}
        onClick=${() => runApprove({ candidate: c })}>Continue on ${formatCandidateLabel(c)}</button>`)}
      <button type="button" ref=${pickerBtnRef} class="btn fo-alt" aria-haspopup="dialog" disabled=${busy || op.resolved}
        onClick=${() => setPickerOpen(true)}>Choose another pair…</button>
      ${action.same_pair_retry === true && html`<button type="button" class="btn fo-retry" disabled=${busy || op.resolved}
        onClick=${() => runApprove({ resolution: 'retry_same_pair' })}>Retry same pair</button>`}
      <button type="button" ref=${leaveBtnRef} class="btn fo-leave" aria-haspopup="dialog" disabled=${busy || op.resolved}
        onClick=${() => setLeaveOpen(true)}>Leave failed…</button>
      ${isInbox && onOpenNode && html`<button type="button" class="btn fo-open"
        onClick=${() => onOpenNode(action.node)}>Open node</button>`}
    </div>

    <${FleetPairPicker}
      open=${pickerOpen}
      onClose=${() => setPickerOpen(false)}
      returnFocus=${pickerBtnRef}
      title=${`Continue ${action.node} on another pair`}
      subtitle="Starts a fresh session using the existing workspace and artifacts."
      excludePairs=${[failedCandidate, ...candidates]}
      busy=${busy}
      error=${op.error}
      phone=${phone}
      onConfirm=${(pair) => runApprove({ candidate: pair.candidate })}
    />

    <${LeaveFailedConfirm}
      open=${leaveOpen}
      nodeId=${action.node}
      busy=${busy}
      error=${op.error}
      returnFocus=${leaveBtnRef}
      onCancel=${() => setLeaveOpen(false)}
      onConfirm=${runReject}
    />
  </section>`;
}

// Terminal Failed node › Settings/Brief entry (§6.5): Continue on another pair…
export function FailedContinueBox({ n, phone = false }) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState(null);
  const btnRef = useRef();
  if (!n || n.status !== 'failed') return null;

  const f = n.metrics?.last_failure || null;
  const cls = failureClassLabel(f?.class);
  const verdict = failoverVerdictLabel(n.metrics?.verdict);
  const currentPair = n.model ? `${n.harness}/${n.model}` : n.harness;
  const handoffs = n.metrics?.handoffs;

  return html`<section class="fo-terminal-box">
    <div class="fo-diag-top">
      <strong>Recovery</strong>
      ${cls && html`<span class="fo-class-tag">${cls}</span>`}
      ${verdict && html`<span class="fo-verdict-tag">${verdict}</span>`}
      ${handoffs > 0 && html`<span class="dim">Handoffs ${handoffs}</span>`}
    </div>
    ${f?.summary && html`<div class="fo-summary">${f.summary}</div>`}
    ${retryAfterText(f?.retry_after) && html`<div class="fo-time">${retryAfterText(f.retry_after)}</div>`}
    <button type="button" ref=${btnRef} class="btn pri fo-terminal-btn" aria-haspopup="dialog"
      onClick=${() => { setErr(null); setOpen(true); }}>Continue on another pair…</button>
    <${FleetPairPicker}
      open=${open}
      onClose=${() => setOpen(false)}
      returnFocus=${btnRef}
      title=${`Continue ${n.id} on another pair`}
      subtitle="Runs a handoff continuation in the existing workspace using the selected Fleet pair."
      excludePairs=${[currentPair]}
      busy=${busy}
      error=${err}
      phone=${phone}
      onConfirm=${async (pair) => {
        setBusy(true);
        setErr(null);
        try {
          const ok = await rerun(n.id, { ...n.task, harness: pair.harness, model: pair.model }, 'continue');
          return ok ? { ok: true } : { ok: false, error: 'Could not start continuation.' };
        } finally {
          setBusy(false);
        }
      }}
    />
  </section>`;
}

function UnblockConfirmDialog({ nodeId, depId, busy, error, phone, returnFocus, onCancel, onConfirm }) {
  const confirmFirst = useRef();
  const confirmRoot = useSheetFocus(confirmFirst, onCancel, returnFocus);
  return html`<div class="ph-sheet-scrim fo-confirm-scrim" onClick=${() => !busy && onCancel()}>
    <div class=${'ph-sheet fo-confirm-dialog' + (phone ? ' is-phone' : '')} ref=${confirmRoot} role="dialog" aria-modal="true"
      aria-label=${`Run ${nodeId} without ${depId}`} onClick=${(e) => e.stopPropagation()} onKeyDown=${(e) => e.stopPropagation()}>
      <div class="fo-picker-head">
        <strong>Run ${nodeId} without ${depId}?</strong>
        <button type="button" class="ib" aria-label="Close" disabled=${busy} onClick=${onCancel}><${Icon} n="x" s=${18} /></button>
      </div>
      <p class="fo-confirm-body">References to <code>${depId}</code> will receive an explicit missing-dependency placeholder, and its workspace patch will not be applied.</p>
      ${error && html`<div class="fo-error" role="alert">${error}</div>`}
      <div class="fo-picker-foot">
        <button type="button" class="btn" ref=${confirmFirst} disabled=${busy} onClick=${onCancel}>Cancel</button>
        <button type="button" class="btn pri" disabled=${busy} onClick=${onConfirm}>
          ${busy ? 'Unblocking…' : `Run without ${depId}`}
        </button>
      </div>
    </div>
  </div>`;
}

// Skipped node › Settings/Brief repair panel (§6.5): blocker diagnosis & Run without {dep}…
export function SkippedRepairBox({ n, allNodes, phone = false }) {
  const [confirmDep, setConfirmDep] = useState(null);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState(null);
  const triggerRef = useRef();

  if (!n || n.status !== 'skipped') return null;
  const blockers = skippedBlockers(n, allNodes);
  const reason = formatSkippedReason(blockers);

  const runUnblock = async () => {
    if (!confirmDep || busy) return;
    setBusy(true);
    setErr(null);
    try {
      const res = await unblockNode(n.id, [confirmDep]);
      if (res.ok) setConfirmDep(null);
      else setErr(res.error || 'Could not unblock node.');
    } finally {
      setBusy(false);
    }
  };

  return html`<section class="fo-skipped-box">
    ${reason && html`<div class="fo-skipped-reason">${reason}</div>`}
    <div class="fo-skipped-hint">Will return to Pending when dependencies are repaired.</div>
    ${blockers.length > 0 && html`<div class="fo-skipped-actions">
      ${blockers.map((b) => html`<button type="button" key=${b.id} class="btn"
        onClick=${(e) => { triggerRef.current = e.currentTarget; setErr(null); setConfirmDep(b.id); }}>
        Run without ${b.id}…
      </button>`)}
    </div>`}
    ${confirmDep && html`<${UnblockConfirmDialog}
      nodeId=${n.id}
      depId=${confirmDep}
      busy=${busy}
      error=${err}
      phone=${phone}
      returnFocus=${triggerRef}
      onCancel=${() => setConfirmDep(null)}
      onConfirm=${runUnblock}
    />`}
  </section>`;
}

const FAILOVER_MODES = [
  ['ask', 'Ask', 'Park failed nodes and let you choose a replacement pair.'],
  ['auto', 'Auto', 'Automatically hand off to the first eligible candidate in order.'],
  ['off', 'Off', 'Disable failover; failed nodes stop immediately.'],
];

export function FailoverPolicyEditor({ s, phone = false }) {
  const [addPair, setAddPair] = useState('');
  const isDraft = !s.runId;
  const pol = effectiveFailoverSummary(s);
  const { pairs: addable, loadingCatalog } = eligibleFleetPairs({
    fleet: S.fleet,
    harnesses: S.harnesses,
    excludePairs: pol.to,
  });

  const move = (idx, dir) => {
    const next = [...pol.to];
    const target = idx + dir;
    if (target < 0 || target >= next.length) return;
    [next[idx], next[target]] = [next[target], next[idx]];
    setFailover({ to: next });
  };
  const remove = (idx) => {
    setFailover({ to: pol.to.filter((_, i) => i !== idx) });
  };
  const add = () => {
    if (!addPair) return;
    setFailover({ to: [...pol.to, addPair] });
    setAddPair('');
  };

  if (!isDraft) {
    return html`<div class=${'d-cfg-sec fo-pol' + (phone ? ' is-phone' : '')}>
      <div class="d-cfg-sec-h"><span>Failover</span><span class="dim">${pol.mode}</span></div>
      <div class="d-cfg-list">
        <div class="d-cfg-row"><span>Mode</span><b>${pol.mode}</b></div>
        <div class="d-cfg-row"><span>Candidates</span><b class="cut" title=${pol.to.join(', ') || ''}>${pol.to.length ? pol.to.map(formatCandidateLabel).join(', ') : (pol.mode === 'ask' ? 'Fleet order' : 'None')}</b></div>
        <div class="d-cfg-row"><span>Max handoffs</span><b>${pol.maxHandoffs}</b></div>
      </div>
      ${pol.taskOverrideCount > 0 && html`<div class="d-cfg-note">${pol.taskOverrideCount} task-level failover override${pol.taskOverrideCount === 1 ? '' : 's'} active.</div>`}
      <div class="d-cfg-note">Edits apply on the next run from a draft.</div>
    </div>`;
  }

  return html`<div class=${'d-cfg-sec fo-pol' + (phone ? ' is-phone' : '')}>
    <div class="d-cfg-sec-h"><span>Failover</span><span class="dim">${pol.mode}</span></div>
    <div class="orch-modes" role="group" aria-label="Failover mode">
      ${FAILOVER_MODES.map(([m, label, desc]) => html`<button type="button"
        class=${'orch-pill' + (pol.mode === m ? ' on' : '')} title=${desc} aria-pressed=${pol.mode === m}
        onClick=${() => setFailover({ mode: m })}>${label}</button>`)}
    </div>
    <div class="orch-desc">
      ${pol.mode === 'ask' && !pol.to.length ? 'Uses saved Fleet pairs in run-first order when no candidates are listed.'
        : pol.isAutoWithoutCandidates ? 'No candidates configured — Auto will not pick Fleet models automatically.'
        : FAILOVER_MODES.find(([m]) => m === pol.mode)?.[2]}
    </div>
    ${pol.mode !== 'off' && html`<div class="fo-pol-cands">
      <div class="orch-h-lbl"><span>Ordered candidates</span><span class="dim">${pol.mode === 'auto' ? 'order matters' : 'optional'}</span></div>
      ${pol.to.length > 0 && html`<ul class="fo-pol-list">
        ${pol.to.map((c, i) => html`<li key=${c}>
          <span class="cut" title=${c}>${formatCandidateLabel(c)}</span>
          <span class="fo-pol-btns">
            <button type="button" class="ib sm" aria-label=${`Move ${c} up`} disabled=${i === 0} onClick=${() => move(i, -1)}><${Icon} n="chevU" s=${12} /></button>
            <button type="button" class="ib sm" aria-label=${`Move ${c} down`} disabled=${i === pol.to.length - 1} onClick=${() => move(i, 1)}><${Icon} n="chevD" s=${12} /></button>
            <button type="button" class="ib sm" aria-label=${`Remove ${c}`} onClick=${() => remove(i)}><${Icon} n="x" s=${12} /></button>
          </span>
        </li>`)}
      </ul>`}
      <div class="row-in fo-pol-add">
        <select class="inp" aria-label="Add failover candidate" value=${addPair} disabled=${loadingCatalog} onChange=${(e) => setAddPair(e.target.value)}>
          <option value="">${loadingCatalog ? 'Loading harness catalog…' : 'Add Fleet pair…'}</option>
          ${addable.map((p) => html`<option key=${p.candidate} value=${p.candidate}>${p.label}</option>`)}
        </select>
        <button type="button" class="btn" disabled=${!addPair} onClick=${add}>Add</button>
      </div>
    </div>
    <label class="orch-field fo-pol-max">
      <span>Max handoffs per node</span>
      <input class="inp" type="number" min="0" step="1" aria-label="Max handoffs"
        placeholder="2" value=${pol.hasExplicitMax ? pol.maxHandoffs : ''}
        onInput=${(e) => setFailover({ max_handoffs: e.target.value })} />
    </label>`}
    ${pol.taskOverrideCount > 0 && html`<div class="d-cfg-note">${pol.taskOverrideCount} task-level failover override${pol.taskOverrideCount === 1 ? '' : 's'} preserved.</div>`}
  </div>`;
}
