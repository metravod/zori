import { html, useEffect, useLayoutEffect, useMemo, useRef, useState } from './vendor/preact-htm.js';
import { S, set, useNow, closeDerby, fetchDerby, fetchPatch, openDerbyCompare, focusNode, runNode, openRun } from './store.js';
import { segments } from './compare.js';
import { phoneBack, pushPhone, openPhoneNode, openPhoneRun } from './phone.js';
import { Icon, STATUS, nowSecs, clock, runSecs } from './icons.js';
import MD from './md.js';

export const DERBY_TABS = [['overview', 'Overview'], ['metrics', 'Metrics'], ['code', 'Code'], ['approaches', 'Approaches'], ['scores', 'Scores'], ['timeline', 'Timeline']];
export const ARM_COLORS = ['#86d8d4', '#b9abf5', '#e3bc79', '#9cc6ff', '#a3d977', '#f0a3b4'];
export const METRIC_ROWS = [
  ['verdict', 'Verdict', 'text'],
  ['secs', 'Wall time', 'secs'],
  ['attempts', 'Attempts', 'count'],
  ['nudges', 'Nudges', 'count'],
  ['retries', 'Retries', 'count'],
  ['asks', 'ASKs', 'count'],
  ['timeouts', 'Timeouts', 'count'],
  ['tokens.input', 'Tokens in', 'count'],
  ['tokens.output', 'Tokens out', 'count'],
  ['tokens.cached', 'Cached tokens', 'count'],
  ['tokens.reasoning', 'Reasoning tokens', 'count'],
  ['cost_usd', 'Cost', 'usd'],
  ['usage_source', 'Usage source', 'text'],
  ['check.exit_code', 'Check exit', 'exit'],
  ['check.timed_out', 'Check timed out', 'text'],
  ['check.flaky', 'Check flaky', 'text'],
  ['check.duration_secs', 'Check time', 'secs'],
  ['diff.files', 'Files changed', 'count'],
  ['diff.additions', 'Lines added', 'count'],
  ['diff.deletions', 'Lines removed', 'count'],
];
const GROUPS = { all: 0, some: 1, only: 2 };
const GROUP_GLYPH = { all: '●', some: '◐', only: '○' };
const MAX_DIFF_LINES = 4000;
const TICKS = [10, 30, 60, 120, 300, 600, 1800, 3600];
const NA = { value: null, display: 'n/a', na: true };
const enc = encodeURIComponent;
const range = ([a, b]) => (a === b ? String(a) : `${a}–${b}`);
export const armTitle = (arm) => (arm.run ? 'whole run' : `${arm.harness} · ${arm.model || 'default model'}`);
const exact = (n) => n.toLocaleString('en-US');

export const patchUrl = (run, node, arm) => `/api/runs/${enc(run)}/derby/${enc(node)}?part=patch&arm=${enc(arm)}`;
export const armColor = (report, letter) => ARM_COLORS[Math.max(0, (report?.arms || []).findIndex((a) => a.letter === letter)) % ARM_COLORS.length];
export const armFiles = (arm) => [...new Set([...(arm.diff?.paths || []), ...(arm.diff?.hunks || []).map((h) => h.file), ...(arm.diff?.untracked || [])])];
export const fmtSecs = (s) => (s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`);
export const fmtInt = (n) => (n >= 1e6 ? `${+(n / 1e6).toFixed(1)}M` : n >= 1e4 ? `${+(n / 1e3).toFixed(1)}k` : exact(n));
export const maxScore = (rubric) => (rubric || []).reduce((sum, r) => sum + Math.max(...(r.scale || [0])), 0);
export const pairWith = (pair, letter, letters) => (!pair?.length ? [letter, letters.find((l) => l !== letter)].filter(Boolean)
  : pair.includes(letter) ? pair : [letter, pair[0]]);

const HUNK = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/;
const ESCAPES = { t: 9, n: 10, r: 13, b: 8, f: 12, v: 11 };

function unquote(path) {
  if (!/^".*"$/.test(path)) return path;
  const bytes = [];
  const s = path.slice(1, -1);
  for (let i = 0; i < s.length; i++) {
    if (s[i] !== '\\') { bytes.push(...new TextEncoder().encode(s[i])); continue; }
    const oct = /^[0-7]{1,3}/.exec(s.slice(i + 1));
    if (oct) { bytes.push(parseInt(oct[0], 8)); i += oct[0].length; continue; }
    bytes.push(ESCAPES[s[i + 1]] ?? s.charCodeAt(i + 1));
    i++;
  }
  return new TextDecoder().decode(new Uint8Array(bytes));
}
const pathOf = (raw) => {
  const p = unquote(raw.trim().split('\t')[0]);
  return p === '/dev/null' ? null : p.replace(/^[ab]\//, '');
};

export function parsePatch(text) {
  const files = [];
  let file = null, hunk = null, payload = false;
  for (const line of String(text || '').split('\n')) {
    if (line.startsWith('diff --git ')) {
      // Unquoted Git paths can contain spaces. Text hunks also have ---/+++
      // headers, but binary patches and mode-only changes can have just this pair.
      const names = /^("(?:\\.|[^"\\])*"|a\/.*?) ("(?:\\.|[^"\\])*"|b\/.*)$/.exec(line.slice(11));
      const [a, b] = (names?.slice(1) || []).map(pathOf);
      file = { path: b ?? a ?? '', oldPath: a, newPath: b, added: false, deleted: false, renamed: false, binary: false, oldMode: null, newMode: null, hunks: [] };
      files.push(file);
      hunk = null;
      payload = false;
      continue;
    }
    if (!file) continue;
    if (payload) { if (!line) payload = false; continue; }
    if (hunk && line.startsWith('\\')) { if (hunk.lines.length) hunk.lines.at(-1).noNewline = true; continue; }
    if (hunk && (hunk.oldLeft > 0 || hunk.newLeft > 0)) {
      const kind = line[0] === '+' ? 'add' : line[0] === '-' ? 'del' : line[0] === ' ' || line === '' ? 'ctx' : null;
      const row = { kind, text: line.slice(1), oldNo: null, newNo: null, noNewline: false };
      if (kind === 'add' && hunk.newLeft > 0) { row.newNo = hunk.newNo++; hunk.newLeft--; }
      else if (kind === 'del' && hunk.oldLeft > 0) { row.oldNo = hunk.oldNo++; hunk.oldLeft--; }
      else if (kind === 'ctx' && hunk.oldLeft > 0 && hunk.newLeft > 0) { row.oldNo = hunk.oldNo++; row.newNo = hunk.newNo++; hunk.oldLeft--; hunk.newLeft--; }
      else hunk = null;
      if (hunk) { hunk.lines.push(row); continue; }
    }
    hunk = null;
    const m = HUNK.exec(line);
    if (m) {
      const oldLen = m[2] == null ? 1 : +m[2], newLen = m[4] == null ? 1 : +m[4];
      hunk = { raw: line, heading: m[5].trim(), oldStart: +m[1], oldLen, newStart: +m[3], newLen, oldNo: +m[1], newNo: +m[3], oldLeft: oldLen, newLeft: newLen, lines: [] };
      file.hunks.push(hunk);
    } else if (line.startsWith('--- ')) file.oldPath = pathOf(line.slice(4));
    else if (line.startsWith('+++ ')) {
      file.newPath = pathOf(line.slice(4));
      file.path = file.newPath ?? file.oldPath ?? file.path;
    } else if (line.startsWith('new file mode ')) { file.added = true; file.newMode = line.slice(14).trim(); }
    else if (line.startsWith('deleted file mode ')) { file.deleted = true; file.oldMode = line.slice(18).trim(); }
    else if (line.startsWith('old mode ')) file.oldMode = line.slice(9).trim();
    else if (line.startsWith('new mode ')) file.newMode = line.slice(9).trim();
    else if (/^(rename|copy) (from|to) /.test(line)) {
      const [, side, name] = /^(?:rename|copy) (from|to) (.*)$/.exec(line);
      file.renamed = true;
      if (side === 'from') file.oldPath = unquote(name);
      else file.path = file.newPath = unquote(name);
    }
    else if (line.startsWith('Binary files ')) file.binary = true;
    else if (line.startsWith('GIT binary patch')) { file.binary = true; payload = true; }
    else if (line.startsWith('index ')) file.index = line.slice(6).trim();
  }
  return { files };
}

export const fileDiff = (patch, file) => patch?.files?.find((f) => f.path === file || f.oldPath === file);
const sides = (h) => ({ new: [h.newStart, h.newStart + Math.max(0, h.newLen - 1)], old: h.oldLen ? [h.oldStart, h.oldStart + h.oldLen - 1] : null });
const hits = ([a, b], [c, d]) => a <= d && c <= b;
export function findHunk(file, lines) {
  const want = (lines || []).map(Number).sort((x, y) => x - y);
  if (want.length !== 2) return null;
  const within = (side) => file?.hunks.find((h) => { const r = sides(h)[side]; return r && hits(want, r); });
  return within('new') || within('old') || null;
}
export function hunkLines(file, lines) {
  const hunk = findHunk(file, lines);
  const range = hunk && hunkRange(hunk, lines);
  return range ? hunk.lines.slice(range[0], range[1] + 1) : [];
}
export function hunkRange(hunk, lines) {
  const [a, b] = [...(lines || [])].sort((x, y) => x - y);
  if (!hunk.newLen && a <= hunk.newStart && b >= hunk.newStart) return [0, hunk.lines.length - 1];
  const seats = (pick) => hunk.lines.map((l, i) => [l, i]).filter(([l]) => pick(l)).map(([, i]) => i);
  const post = seats((l) => l.newNo != null && l.newNo >= a && l.newNo <= b);
  const gone = post.length ? post : seats((l) => l.oldNo != null && l.oldNo >= a && l.oldNo <= b);
  return gone.length ? [gone[0], gone.at(-1)] : null;
}
export function diffBlocks(file, max = MAX_DIFF_LINES, target = null) {
  const blocks = [];
  let left = max;
  for (const hunk of file?.hunks || []) {
    if (left <= 0 && hunk !== target) continue;
    blocks.push({ hunk, lines: hunk === target ? hunk.lines : hunk.lines.slice(0, left) });
    left -= hunk.lines.length;
  }
  const total = (file?.hunks || []).reduce((sum, h) => sum + h.lines.length, 0);
  return { blocks, hidden: Math.max(0, total - blocks.reduce((sum, b) => sum + b.lines.length, 0)) };
}

export function heatmapModel({ arms, overlap }, parsed = {}) {
  const letters = arms.map((a) => a.letter);
  const touched = new Map();
  for (const arm of arms) {
    for (const file of armFiles(arm)) {
      if (!touched.has(file)) touched.set(file, new Set());
      touched.get(file).add(arm.letter);
    }
  }
  // The server can name files in overlap even if their patches have no text hunks.
  for (const file of overlap?.all || []) touched.set(file, new Set(letters));
  for (const [file, owners] of Object.entries(overlap?.some || {})) touched.set(file, new Set(owners));
  for (const [letter, files] of Object.entries(overlap?.only || {})) {
    for (const file of files) touched.set(file, new Set([letter]));
  }
  // Binary and mode-only changes may have no entry in the artifact hunk index.
  for (const [letter, patch] of Object.entries(parsed)) {
    for (const { path } of patch.files) {
      if (!touched.has(path)) touched.set(path, new Set());
      touched.get(path).add(letter);
    }
  }
  const rows = [...touched].map(([file, owners]) => ({
    file, owners: letters.filter((l) => owners.has(l)),
    group: owners.size === letters.length ? 'all' : owners.size > 1 ? 'some' : 'only',
  }));
  rows.sort((a, b) => GROUPS[a.group] - GROUPS[b.group] || a.file.localeCompare(b.file));
  return { letters, rows };
}

export function deltaStrip(delta) {
  if (!delta?.factor || !Object.keys(delta.values || {}).length) return null;
  const show = (v) => (Array.isArray(v) ? (v.length ? v.join(', ') : 'none') : v == null || v === '' ? 'none' : String(v));
  const entries = Object.entries(delta.values);
  return {
    factor: delta.factor,
    pair: entries.map(([letter]) => letter),
    values: entries.map(([letter, v]) => ({ letter, label: show(v) })),
    text: `${entries.map(([letter]) => letter).join(' vs ')} — differ in ${delta.factor}: ${entries.map(([letter, v]) => `${letter} (${show(v)})`).join(' · ')}`,
  };
}

const numeric = (v, display, title) => ({ value: v, raw: String(v), display, na: false, title });
export function metricValue(arm, key) {
  const [group, name] = key.split('.');
  const m = arm.metrics || {}, c = arm.check || {};
  if (key === 'check.exit_code') {
    if (!c.ran) return { ...NA, title: c.reason ? `check not run: ${c.reason}` : 'check not run' };
    if (c.timed_out) return { value: null, display: 'timeout', na: true, title: 'the check timed out' };
    return c.exit_code == null ? { ...NA } : numeric(c.exit_code, String(c.exit_code));
  }
  if (key === 'check.timed_out') return c.ran ? numeric(c.timed_out ? 1 : 0, c.timed_out ? 'timed out' : 'no') : { ...NA };
  if (key === 'check.flaky') return c.ran ? { value: null, display: c.flaky ? 'flaky' : 'stable', na: false, text: true } : { ...NA };
  if (key === 'check.duration_secs') return c.ran && typeof c.duration_secs === 'number' ? numeric(c.duration_secs, fmtSecs(c.duration_secs), `${c.duration_secs}s`) : { ...NA };
  if (group === 'diff') { const v = arm.diff?.[name]; return typeof v === 'number' ? numeric(v, String(v)) : { ...NA }; }
  if (group === 'tokens') { const v = m.tokens?.[name]; return typeof v === 'number' ? numeric(v, fmtInt(v), exact(v)) : { ...NA }; }
  if (key === 'cost_usd') return typeof m.cost_usd === 'number' ? numeric(m.cost_usd, `$${m.cost_usd.toFixed(2)}`, `$${m.cost_usd}`) : { ...NA };
  if (key === 'verdict' || key === 'usage_source') return typeof m[key] === 'string' && m[key] ? { value: null, display: m[key], na: false, text: true } : { ...NA };
  const v = m[key];
  if (typeof v !== 'number') return { ...NA };
  return key === 'secs' ? numeric(v, fmtSecs(v), `${v}s`) : numeric(v, fmtInt(v), exact(v));
}

export function metricsMatrix(arms) {
  const rows = METRIC_ROWS.map(([key, label, kind]) => {
    const cells = Object.fromEntries(arms.map((a) => [a.letter, metricValue(a, key)]));
    const values = Object.values(cells);
    const max = Math.max(0, ...values.map((c) => c.value ?? 0));
    const bars = kind === 'count' || kind === 'secs' || kind === 'usd';
    for (const c of values) c.bar = bars && max > 0 && !c.na ? c.value / max : null;
    return { key, label, kind, max, cells };
  });
  return { columns: arms.map((a) => a.letter), rows };
}

export function evidenceView(score, report, patches = {}) {
  const ev = score?.evidence || {}, match = ev.match || 'exact';
  const arm = report.arms.find((a) => a.letter === score?.arm);
  const base = { arm, criterion: score.criterion, score: score.score, note: score.note || '', match, anchored: match !== 'none' };
  if (ev.kind === 'metric') return { ...base, kind: 'metric', key: ev.metric, metric: metricValue(arm, ev.metric) };
  if (ev.kind === 'hunk') {
    const patch = patches[score.arm];
    const file = patch?.text ? fileDiff(parsePatch(patch.text), ev.file) : null;
    const snippet = match !== 'none' && file && !file.binary ? hunkLines(file, ev.lines) : [];
    return { ...base, kind: 'hunk', file: ev.file, lines: ev.lines, label: ev.lines?.length === 2 ? `${ev.file}:${range(ev.lines)}` : ev.file || '',
      binary: !!file?.binary, patch: patch?.text != null ? 'ready' : patch?.error ? 'error' : 'loading', snippet: snippet.length ? snippet : null };
  }
  if (ev.kind === 'quote') return { ...base, kind: 'quote', quote: ev.quote, tier: match, start: ev.start ?? null, end: ev.end ?? null };
  return { ...base, kind: 'none' };
}

// Commands run from the project root. Paths may contain spaces or shell metacharacters.
const shellWord = (s) => /^[A-Za-z0-9_./-]+$/.test(s) ? s : "'" + s.replaceAll("'", "'\\''") + "'";
export function applyCommands(arm) {
  const files = armFiles(arm), branch = arm.branch || '';
  return {
    files, branch,
    checkout: files.length ? `git --literal-pathspecs checkout --no-overlay ${shellWord(branch)} -- ${files.map(shellWord).join(' ')}` : null,
    merge: `git merge ${shellWord(branch)}`,
  };
}

export function synthesizeCompare(report) {
  const arms = report.arms || [], total = arms.length;
  const groups = new Map();
  for (const item of report.approaches || []) {
    if (!groups.has(item.title)) groups.set(item.title, []);
    groups.get(item.title).push(item);
  }
  const ideas = [...groups].map(([title, items], i) => {
    const quotes = items.map((item) => {
      const a = item.anchor || {};
      return a.kind === 'quote' && a.quote != null
        ? { source: item.arm, text: a.quote, match: a.match || 'none', score: a.score ?? 0, start: a.start ?? null, end: a.end ?? null }
        : { source: item.arm, text: item.title, match: 'none', score: 0, start: null, end: null };
    });
    const covered = new Set(quotes.map((q) => q.source)).size;
    return { id: 'd' + i, kind: total > 1 && covered === total ? 'shared' : covered >= 2 ? 'partial' : 'orphan', title, summary: null, quotes };
  });
  return {
    run: report.run, node: report.node, status: report.status, state: report.state || 'missing', error: report.error ?? null,
    turn: report.turn ?? null, analysis: report.analysis || '',
    sources: arms.map((arm) => ({ id: arm.letter, harness: arm.harness, model: arm.model, status: arm.status, output: arm.output || '',
      metrics: { secs: arm.metrics?.secs ?? 0, turns: arm.turns ?? arm.metrics?.attempts ?? 0, attempts: arm.metrics?.attempts ?? 0 } })),
    ideas, unanchored: report.unanchored ?? 0, fixes: report.fixes ?? { sent: 0, max: 0 }, generated_at: report.generated_at ?? null,
  };
}

export function timelineModel(arms, snap, tnow = nowSecs()) {
  const lanes = arms.map((arm) => {
    const node = snap?.nodes?.[arm.id];
    const attempts = (node?.attempts || []).map((a, i) => ({ i, queuedAt: a.queued_at ?? null, start: a.started_at,
      execEnd: a.execution_ended_at ?? a.ended_at ?? tnow, end: a.ended_at ?? tnow, status: a.status || 'running', verdict: a.verdict || a.status || 'running' }));
    return { arm, attempts, nudges: node?.nudges || [] };
  });
  const starts = lanes.flatMap((l) => l.attempts.flatMap((a) => [a.queuedAt, a.start]).filter((x) => x != null));
  const t0 = starts.length ? Math.min(...starts) : snap?.created_at ?? tnow;
  const t1 = Math.max(t0 + 10, tnow, ...lanes.flatMap((l) => l.attempts.map((a) => a.end)));
  return { lanes, t0, t1, win: t1 - t0 };
}

export function scoreTint(criterion, score) {
  const scale = criterion?.scale || [];
  const span = scale.length > 1 ? scale.at(-1) - scale[0] : 0;
  const position = span > 0 ? Math.max(0, Math.min(1, (score - scale[0]) / span)) : 1;
  const mix = [227, 162, 26].map((low, i) => Math.round(low + ([59, 140, 255][i] - low) * position));
  return { position, color: `rgba(${mix.join(',')},.32)` };
}

export function normalizeReport(report) {
  return report && { ...report, arms: report.arms || [], rubric: report.rubric || [], approaches: report.approaches || [], scores: report.scores || [], verdicts: report.verdicts || [] };
}

export function checkState(check) {
  if (!check?.ran) return { ok: null, icon: '–', text: 'no check', title: check?.reason ? `check not run: ${check.reason}` : 'no check ran for this arm', log: '' };
  if (check.timed_out) return { ok: false, icon: '⏱', text: 'timed out', title: 'the check timed out', log: check.log_tail || '' };
  const flaky = check.flaky ? ' · flaky' : '';
  return { ok: check.exit_code === 0 && !check.flaky, icon: check.exit_code === 0 ? '✓' : '✗', text: `exit ${check.exit_code}${flaky}`, title: check.flaky ? 'check repeats disagreed' : '', log: check.log_tail || '' };
}
const tokensTitle = (m) => (!m.tokens ? `Tokens: n/a (usage source ${m.usage_source || 'none'})`
  : `in ${m.tokens.input ?? 'n/a'} · out ${m.tokens.output ?? 'n/a'}${m.tokens.cached != null ? ` · cached ${m.tokens.cached}` : ''}${m.tokens.reasoning != null ? ` · reasoning ${m.tokens.reasoning}` : ''} · usage source ${m.usage_source || 'none'}`);
const tokensTotal = (m) => (typeof m.tokens?.input === 'number' && typeof m.tokens.output === 'number' ? m.tokens.input + m.tokens.output : null);
const quoteRanges = (report, letter) => [
  ...(report.approaches || []).filter((a) => a.arm === letter && a.anchor?.kind === 'quote').map((a) => ({ ...a.anchor, id: 'a:' + a.id, kind: 'shared' })),
  ...(report.scores || []).filter((x) => x.arm === letter && x.evidence?.kind === 'quote').map((x) => ({ ...x.evidence, id: 's:' + x.criterion, kind: 'partial' })),
];
const armLine = (arm, live) => {
  const secs = arm.metrics?.secs ?? (live?.started_at != null ? runSecs(live) : null);
  return typeof secs === 'number' ? fmtSecs(secs) : 'n/a';
};
const PREFIX = { add: '+', del: '-', ctx: ' ' };

function ApplyBody({ arm, run, node, onCopy }) {
  const cmds = applyCommands(arm);
  const row = (label, text, hint) => html`<div class="db-cmd"><div class="db-cmd-t"><span class="dim">${label}</span>
      <button class="btn" onClick=${() => onCopy(text)}><${Icon} n="dup" s=${12} /> Copy</button></div><code>${text}</code>${hint && html`<div class="dim hint">${hint}</div>`}</div>`;
  return html`<div class="db-apply-body">
    <div class="db-branch"><span class="dim">Branch</span> <code>${cmds.branch || 'No retained branch'}</code>
      ${cmds.branch && html`<button class="ib" aria-label="Copy branch" onClick=${() => onCopy(cmds.branch)}><${Icon} n="dup" s=${12} /></button>`}</div>
    ${arm.metrics?.workspace_fallback && html`<p>${arm.metrics.workspace_fallback}</p>`}
    ${cmds.branch && cmds.checkout && row('Restore files from the branch', cmds.checkout, 'Run from the project root.')}
    ${cmds.branch && row('Or merge the whole branch', cmds.merge)}
    ${cmds.branch && html`<div class="row-in db-patch"><a class="btn" href=${patchUrl(run, node, arm.letter)} download=${`${arm.id}.patch`}><${Icon} n="artifacts" s=${12} /> ${arm.id}.patch</a><span class="dim hint">git apply in the project</span></div>`}
  </div>`;
}

function ApplyMenu({ arm, run, node, phone, anchor, onClose }) {
  const [feedback, setFeedback] = useState('');
  const copy = async (text) => {
    try { await navigator.clipboard.writeText(text); setFeedback('Copied'); }
    catch { setFeedback('Clipboard unavailable. Select the command to copy it.'); }
  };
  const pop = useRef();
  const [pos, setPos] = useState(null);
  useLayoutEffect(() => {
    if (phone || !anchor || !pop.current) return;
    const r = anchor.getBoundingClientRect(), w = pop.current.offsetWidth, h = pop.current.offsetHeight;
    setPos({ left: Math.max(8, Math.min(r.right - w, innerWidth - w - 8)), top: Math.max(8, Math.min(innerHeight - h - 8, r.top - h - 8 >= 8 ? r.top - h - 8 : r.bottom + 8)) });
  }, [phone, anchor]);
  return html`<div class="db-scrim" onClick=${onClose} />
    <div class=${'db-apply' + (phone ? ' sheet' : '')} ref=${pop} style=${phone ? null : pos || { left: -9999, top: -9999 }} role="dialog" aria-label=${`Apply ${arm.id}`}>
      <header class="db-overlay-head"><h3>Get the work back into the project</h3><button class="ib" aria-label="Close" onClick=${onClose}><${Icon} n="x" /></button></header>
      <${ApplyBody} arm=${arm} run=${run} node=${node} onCopy=${copy} />
      <p class="db-copy-msg" role="status">${feedback}</p>
    </div>`;
}

export function ArmCard({ s, report, arm, max, phone }) {
  const d = s.derby;
  const verdict = report.verdicts.find((v) => v.arm === arm.letter);
  const c = checkState(arm.check), m = arm.metrics || {};
  const status = s.snap?.nodes?.[arm.id]?.status || arm.status;
  const tokens = tokensTotal(m);
  const [button, setButton] = useState(null);
  const list = (glyph, kind, plural, items) => html`<details><summary>${glyph} ${items.length} ${items.length === 1 ? kind : plural}</summary>
    ${items.length ? html`<ul>${items.map((x) => html`<li key=${x}>${x}</li>`)}</ul>` : html`<div class="dim">none</div>`}</details>`;
  return html`<article class=${'db-card' + (verdict ? '' : ' unscored')} style=${{ '--arm': armColor(report, arm.letter) }}>
    <header class="db-card-h"><b class="db-letter">${arm.letter}</b>
      <div class="db-card-id"><b title=${arm.id}>${arm.id}</b><span class="dim">${armTitle(arm)}</span>
        ${arm.run && html`<button class="chip" title="Open the compared run" onClick=${() => (phone ? openPhoneRun(arm.run) : openRun(arm.run))}>run</button>`}</div>
      <i class=${'dot st-' + status} title=${status} /></header>
    <div class="db-skills">${arm.skills?.length ? arm.skills.map((skill) => html`<span class="chip" key=${skill}>${skill}</span>`) : html`<span class="dim">No skills</span>`}${arm.condition && html`<span class="chip" title="Experiment condition">${arm.condition}</span>`}</div>
    <div class="db-score">${verdict
      ? html`<b>${verdict.score}<small>/${max}</small></b><i class="db-track"><i class="db-fill" style=${{ width: `${max ? (Math.min(verdict.score, max) / max) * 100 : 0}%`, background: 'var(--arm)' }} /></i>`
      : html`<span class="dim">No verdict yet · ${status}</span>`}</div>
    <div class="db-facts">
      <span class=${'db-check ' + (c.ok === true ? 'ok' : c.ok === false ? 'bad' : 'none')} title=${c.title}>${c.icon} ${c.text}</span>
      <span title="Wall time, first spawn to settle">${typeof m.secs === 'number' ? fmtSecs(m.secs) : 'n/a'}</span>
      <span title=${tokensTitle(m)}><${Icon} n="tokens" s=${12} /> ${tokens == null ? 'n/a' : fmtInt(tokens)}</span>
      ${arm.run && html`<span title="Failed / skipped nodes inside the compared run">${arm.failed_nodes || 0} failed · ${arm.skipped_nodes || 0} skipped</span>`}
    </div>
    ${c.log && html`<details class="db-log"><summary>Check log</summary><pre>${c.log}</pre></details>`}
    ${arm.nodes?.length ? html`<details class="db-stages"><summary><${Icon} n="branch" s=${12} /> ${arm.run ? 'Run' : 'Pipeline'} · ${arm.nodes.length} ${arm.run ? 'node' : 'stage'}${arm.nodes.length === 1 ? '' : 's'}</summary>
      <ul>${arm.nodes.map((n) => html`<li key=${n.alias}>
        <div class="db-stage-h"><b>${n.alias}</b><i class=${'dot st-' + (n.status || '')} title=${n.status || ''} /><span class="dim">${n.status || ''}${typeof n.metrics?.secs === 'number' ? ` · ${fmtSecs(n.metrics.secs)}` : ''}${typeof n.metrics?.cost_usd === 'number' ? ` · $${n.metrics.cost_usd.toFixed(2)}` : ''}</span>
          ${n.diff?.files != null && html`<span class="dim">${n.diff.files} files +${n.diff.additions ?? 0}/-${n.diff.deletions ?? 0}</span>`}
          ${n.patch_truncated && html`<span class="dim" title="The stage patch exceeded the dossier budget">patch truncated</span>`}</div>
        ${n.output && html`<pre class="db-stage-out">${n.output}</pre>`}
      </li>`)}</ul></details>` : null}
    ${verdict && html`<div class="db-verdict">${list('✓', 'strength', 'strengths', verdict.strengths || [])}${list('✗', 'weakness', 'weaknesses', verdict.weaknesses || [])}</div>`}
    <footer class="db-card-f">
      <button class="btn" ref=${setButton} aria-expanded=${d.apply === arm.letter}
        onClick=${() => set({ derby: { ...S.derby, apply: d.apply === arm.letter ? null : arm.letter } })}><${Icon} n="branch" s=${12} /> Apply</button>
      ${typeof m.cost_usd === 'number' && html`<span class="dim" title="Cost, as the CLI reported it">$${m.cost_usd.toFixed(2)}</span>`}
    </footer>
    ${d.apply === arm.letter && html`<${ApplyMenu} arm=${arm} run=${report.run} node=${d.node} phone=${phone} anchor=${button}
      onClose=${() => set({ derby: { ...S.derby, apply: null } })} />`}
  </article>`;
}

function Overview({ s, report, phone }) {
  const max = maxScore(report.rubric), delta = deltaStrip(report.delta), check = report.check;
  const analysisHTML = useMemo(() => ({ __html: MD.render(report.analysis || '') }), [report.analysis]);
  return html`<div class="db-scroll db-overview">
    ${delta && html`<div class="db-delta" role="status"><${Icon} n="compare" s=${12} /><b>${delta.pair.join(' vs ')}</b><span>differ in</span><b>${delta.factor}</b><span>:</span>
      ${delta.values.map(({ letter, label }) => html`<span class="db-delta-v" key=${letter}><b>${letter}</b> (${label})</span>`)}
      <button class="btn" title="Show these two arms side by side" onClick=${() => set({ derby: { ...S.derby, tab: 'code', arm: delta.pair, jump: null } })}>Compare in Code</button></div>`}
    <div class="db-check-cmd">${check?.command
      ? html`<span><${Icon} n="logs" s=${12} /> Check <code>${check.command}</code></span><span class="dim">timeout ${fmtSecs(check.timeout_secs)} · ${report.arms.filter((arm) => arm.check?.ran).length}/${report.arms.length} arms checked${check.repeats > 1 ? ` · ×${check.repeats} repeats` : ''}</span>`
      : html`<span class="dim">No check command on this derby node</span>`}</div>
    <div class="db-cards">${report.arms.map((arm) => html`<${ArmCard} key=${arm.letter} s=${s} report=${report} arm=${arm} max=${max} phone=${phone} />`)}</div>
    ${(report.analysis || report.difference) && html`<section class="db-judge">
      <div class="db-legend">${report.arms.map((a) => html`<span key=${a.letter}><b class="db-letter" style=${{ '--arm': armColor(report, a.letter) }}>${a.letter}</b> ${a.id}</span>`)}</div>
      <div class="md db-prose" dangerouslySetInnerHTML=${analysisHTML} />
      ${report.difference && html`<aside class=${'db-callout' + (report.difference.exists ? ' yes' : ' no')}>
        <div class="db-callout-h">Is there a difference? <b>${report.difference.exists ? 'Yes' : 'No'}</b></div><p>${report.difference.answer}</p></aside>`}
    </section>`}
    ${report.state === 'missing' && html`<div class="empty big">No verdict yet · ${report.status}<br /><span class="dim">The judge has not produced a zori-derby block for this node.</span></div>`}

  </div>`;
}

function Metrics({ report }) {
  const model = useMemo(() => metricsMatrix(report.arms), [report]);
  return html`<div class="db-scroll"><table class="db-matrix"><thead><tr><th class="db-key">Metric</th>
      ${model.columns.map((letter, i) => html`<th key=${letter}><i class="db-swatch" style=${{ background: ARM_COLORS[i % ARM_COLORS.length] }} />${letter}</th>`)}</tr></thead>
    <tbody>${model.rows.map((row) => html`<tr key=${row.key}><th class="db-key" title=${row.key}><span>${row.label}</span><code>${row.key}</code></th>
      ${model.columns.map((letter, i) => { const c = row.cells[letter]; return html`<td key=${letter} class=${c.na ? 'na' : ''} title=${c.title || c.display}>
        <span>${c.display}</span>${c.bar != null && html`<i class="db-track"><i class="db-fill db-bar" style=${{ width: `${Math.round(c.bar * 100)}%`, background: ARM_COLORS[i % ARM_COLORS.length] }} /></i>`}</td>`; })}</tr>`)}</tbody></table></div>`;
}

function Heatmap({ heat, report, file, onPick }) {
  return html`<div class="db-heat-wrap"><table class="db-heat"><thead><tr><th class="db-key">File</th>
      ${heat.letters.map((l, i) => html`<th key=${l} title=${report.arms.find((a) => a.letter === l)?.id}><i class="db-swatch" style=${{ background: ARM_COLORS[i % ARM_COLORS.length] }} />${l}</th>`)}</tr></thead>
    <tbody>${heat.rows.map((row) => html`<tr key=${row.file} class=${row.file === file ? 'sel' : ''}>
      <th class="db-key"><button aria-pressed=${row.file === file} title=${`${row.file} · ${row.group} (${row.owners.join(', ')})`} onClick=${() => onPick(row.file)}>
        <i class=${'db-glyph g-' + row.group} aria-hidden="true">${GROUP_GLYPH[row.group]}</i><span>${row.file}</span></button></th>
      ${heat.letters.map((l) => html`<td key=${l}>${row.owners.includes(l) && html`<i class=${'db-cell g-' + row.group} title=${`${l} touched ${row.file}`} />`}</td>`)}</tr>`)}</tbody></table>
    <div class="db-heat-legend">${Object.entries(GROUP_GLYPH).map(([group, glyph]) => html`<span key=${group}><i class=${'db-glyph g-' + group}>${glyph}</i> ${group === 'all' ? 'all arms' : group === 'some' ? 'some arms' : 'one arm'}</span>`)}</div></div>`;
}

function PairPicker({ report, pair, onChange }) {
  const pick = (i) => (e) => {
    const next = [...pair];
    next[i] = e.target.value;
    if (next[i] === pair[1 - i]) next[1 - i] = pair[i];
    onChange(next);
  };
  return html`<div class="row-in db-pair">${pair.map((l, i) => html`<select key=${i} class="inp" aria-label=${`${i ? 'Right' : 'Left'} arm`} value=${l} onChange=${pick(i)}>
      ${report.arms.map((a) => html`<option key=${a.letter} value=${a.letter}>${a.letter} · ${a.id}</option>`)}</select>`)}
    ${pair.length === 2 && html`<button class="ib" aria-label="Swap arms" title="Swap arms" onClick=${() => onChange([pair[1], pair[0]])}><${Icon} n="compare" s=${13} /></button>`}</div>`;
}

function DiffPane({ s, report, arm, file, touched, parsed, jump }) {
  const d = s.derby;
  const patch = s.derbyPatches[arm.letter];
  const entry = parsed && fileDiff(parsed, file);
  const index = (arm.diff?.hunks || []).filter((h) => h.file === file);
  const body = useRef();
  const [focus, setFocus] = useState(null);
  useEffect(() => { setFocus(jump && jump.file === file ? { lines: jump.lines, at: jump.at } : null); }, [jump?.at, file]);
  const scrollTo = (hunk, lines) => {
    const el = body.current, block = el?.querySelector(`[data-hunk="${hunk.newStart}"]`);
    if (!el || !block) return;
    const target = (lines && block.querySelector('.dl.target')) || block;
    el.scrollTop += target.getBoundingClientRect().top - el.getBoundingClientRect().top - el.clientHeight / 3;
  };
  useLayoutEffect(() => {
    if (!entry?.hunks.length) return;
    const found = focus && findHunk(entry, focus.lines);
    scrollTo(found || entry.hunks[0], found ? focus.lines : null);
  }, [patch?.text, file, focus?.at]);
  const targetHunk = focus && findHunk(entry, focus.lines);
  const targetRange = targetHunk && hunkRange(targetHunk, focus.lines);
  const { blocks, hidden } = diffBlocks(entry, MAX_DIFF_LINES, targetHunk);
  const lineRow = (hunk) => (l, i) => [
    html`<div key=${(l.newNo ?? 'o' + l.oldNo) + l.kind} class=${'dl ' + l.kind + (hunk === targetHunk && targetRange && i >= targetRange[0] && i <= targetRange[1] ? ' target' : '')}>
      <i>${l.oldNo ?? ''}</i><i>${l.newNo ?? ''}</i><span><b>${PREFIX[l.kind]}</b>${l.text || ' '}</span></div>`,
    l.noNewline && html`<div key="nonl" class="dl nonl">\\ No newline at end of file</div>`,
  ];
  const block = ({ hunk, lines }) => html`<div class="dl-hunk" key=${hunk.newStart} data-hunk=${hunk.newStart}>
      <div class="dl-h">${hunk.raw}</div>
      ${lines.map(lineRow(hunk))}
    </div>`;
  let content;
  if (!arm.diff) content = html`<div class="empty">No diff was captured for arm ${arm.letter}</div>`;
  else if (patch?.error) content = html`<div class="empty err" role="alert">${patch.error}</div>`;
  else if (patch?.text == null) content = html`<div class="empty">Loading patch…</div>`;
  else if (!touched) content = html`<div class="empty">${file ? 'Not touched by arm ' + arm.letter : 'No changed files'}</div>`;
  else if (entry?.binary) content = html`<div class="empty">Binary file — its contents are not shown in the patch</div>`;
  else if (!entry) content = html`<div class="empty">${file} is not in this arm's patch</div>`;
  else if (!blocks.length) content = html`<div class="empty">No text hunks in this file change</div>`;
  else content = html`${blocks.map(block)}${hidden > 0 && html`<div class="empty">… ${hidden} more lines — download the patch</div>`}`;
  return html`<article class="db-pane">
    <header class="db-pane-h"><b class="db-letter" style=${{ '--arm': armColor(report, arm.letter) }}>${arm.letter}</b><b>${arm.id}</b><span class="dim">${armTitle(arm)}</span>
      <a class="btn" href=${patchUrl(report.run, d.node, arm.letter)} download=${`${arm.id}.patch`} title="Download this arm's patch"><${Icon} n="artifacts" s=${12} /> patch</a></header>
    ${index.length > 0 && html`<div class="db-hunks"><span class="dim">Hunks</span>${index.map((h) => html`<button key=${range(h.lines)} class="chip" title=${`Scroll to ${file}:${range(h.lines)}`}
      onClick=${() => setFocus({ lines: h.lines, at: Date.now() })}>${range(h.lines)}</button>`)}</div>`}
    <div class="db-pane-body" ref=${body} tabindex="0" aria-label=${`Diff of ${file} for arm ${arm.letter}`}>${content}</div>
  </article>`;
}

function Code({ s, report, phone }) {
  const d = s.derby;
  const parsed = useMemo(() => Object.fromEntries(Object.entries(s.derbyPatches)
    .filter(([, patch]) => patch.text != null)
    .map(([letter, patch]) => [letter, parsePatch(patch.text)])), [s.derbyPatches]);
  const heat = useMemo(() => heatmapModel(report, parsed), [report, parsed]);
  const delta = deltaStrip(report.delta);
  const pair = (d.arm || delta?.pair || heat.letters.slice(0, 2)).filter((l) => heat.letters.includes(l));
  const file = d.file && heat.rows.some((r) => r.file === d.file) ? d.file : heat.rows[0]?.file;
  useEffect(() => { pair.forEach((letter) => fetchPatch(d.node, letter)); }, [report, d.node, pair.join()]);
  const change = (patch) => set({ derby: { ...S.derby, ...patch } });
  const shown = pair.map((l) => report.arms.find((a) => a.letter === l)).filter(Boolean);
  if (!shown.length) return html`<div class="empty big">No arms to compare yet</div>`;
  const picker = html`<div class="db-pair-bar">${pair.length > 1 && html`<span class="dim">arms:</span>`}
    <${PairPicker} report=${report} pair=${pair} onChange=${(arm) => change({ arm, jump: null })} />
    ${delta && delta.pair.join() === pair.join() && html`<span class="chip" title=${delta.text}>delta pair</span>`}</div>`;
  const owners = heat.rows.find((r) => r.file === file)?.owners || [];
  const pane = (arm) => html`<${DiffPane} key=${arm.letter} s=${s} report=${report} arm=${arm} file=${file} parsed=${parsed[arm.letter]} touched=${owners.includes(arm.letter)} jump=${d.jump?.arm === arm.letter ? d.jump : null} />`;
  if (phone) {
    const [first] = shown, other = shown.find((a) => a.letter !== first.letter);
    const rows = heat.rows.filter((r) => r.owners.includes(first.letter));
    const pickArm = (a) => change({ arm: [a.letter, other && other.letter !== a.letter ? other.letter : first.letter], jump: null });
    const list = html`<div class="db-file-list">${rows.map((row) => html`<button key=${row.file} class="db-file" onClick=${() => change({ file: row.file, jump: null })}>
        <i class=${'db-glyph g-' + row.group} aria-hidden="true">${GROUP_GLYPH[row.group]}</i><span>${row.file}</span>
        <small class="dim">${row.owners.length === heat.letters.length ? 'all arms' : row.owners.join(', ')}</small></button>`)}
      ${!rows.length && html`<div class="empty">Arm ${first.letter} touched no files</div>`}</div>`;
    const open = html`<div class="db-phone-file"><b>${file}</b>
        ${other && html`<div class="db-seg" role="group" aria-label="Arm shown">${[first, other].map((a) => html`<button key=${a.letter} aria-pressed=${a.letter === first.letter} onClick=${() => pickArm(a)}>${a.letter}</button>`)}</div>`}
        <button class="ib" aria-label="Back to the file list" onClick=${() => change({ file: null, jump: null })}><${Icon} n="x" /></button></div>`;
    return html`<div class="db-scroll db-code-phone">${picker}${d.file && file ? [open, pane(first)] : list}</div>`;
  }
  return html`<div class="db-code">
    <${Heatmap} heat=${heat} report=${report} file=${file} onPick=${(f) => change({ file: f, jump: null })} />
    <div class="db-side">${picker}<div class="db-diffs">${shown.map(pane)}</div></div>
  </div>`;
}

function Approaches({ report, onHunk, onQuote }) {
  const sections = report.arms.map((arm) => {
    const items = report.approaches.filter((a) => a.arm === arm.letter);
    const rows = items.map((a) => {
      const anchor = a.anchor || {};
      const chip = anchor.kind === 'hunk'
        ? html`<button class="chip db-anchor" title=${`Open ${anchor.file}:${range(anchor.lines || [])} in Code`}
            disabled=${anchor.match === 'none'} onClick=${() => onHunk({ arm: a.arm, file: anchor.file, lines: anchor.lines })}>
            <${Icon} n="logs" s=${11} /> ${anchor.file}:${range(anchor.lines || [])}</button>`
        : html`<button class="chip db-anchor quote" title=${anchor.quote || a.title}
            onClick=${() => onQuote({ arm: a.arm, id: 'a:' + a.id, start: anchor.start, end: anchor.end, text: anchor.quote || a.title, match: anchor.match })}>
            <span>❝${anchor.quote || a.title}❞</span></button>`;
      return html`<div class="db-appr" key=${a.id}><span class="db-title">${a.title}</span>${chip}
        ${anchor.match === 'none' && html`<span class="unanchored" title="Anchor not found">⚠</span>`}</div>`;
    });
    return html`<section key=${arm.letter} class="db-appr-arm" style=${{ '--arm': armColor(report, arm.letter) }}>
      <header><b class="db-letter">${arm.letter}</b><b>${arm.id}</b><span class="dim">${armTitle(arm)}</span><span class="dim">${items.length}</span></header>
      ${rows}${!items.length && html`<div class="empty sm">No approaches for this arm yet</div>`}</section>`;
  });
  return html`<div class="db-scroll db-approaches">${sections}
    ${!report.approaches.length && html`<div class="empty">${report.state === 'missing' ? 'No verdict yet' : 'No approaches in the report'}</div>`}</div>`;
}

function Scores({ s, report }) {
  const cell = s.derby.cell, max = maxScore(report.rubric);
  const change = (patch) => set({ derby: { ...S.derby, ...patch } });
  const head = html`<tr><th class="db-key">Criterion</th>${report.arms.map((a) => html`<th key=${a.letter} style=${{ '--arm': armColor(report, a.letter) }}><i class="db-swatch" />${a.letter}</th>`)}</tr>`;
  const rows = report.rubric.map((r) => {
    const cells = report.arms.map((a) => {
      const sc = report.scores.find((x) => x.arm === a.letter && x.criterion === r.key);
      const on = !!sc && cell?.arm === a.letter && cell.criterion === r.key;
      const button = sc && html`<button class="db-score-cell" style=${{ background: scoreTint(r, sc.score).color }} aria-pressed=${on}
          aria-label=${`${a.letter} · ${r.name}: ${sc.score}${r.labels?.[sc.score] ? ` — ${r.labels[sc.score]}` : ''}`}
          onClick=${() => change({ cell: on ? null : { arm: a.letter, criterion: r.key } })}>${sc.score}</button>`;
      return html`<td key=${a.letter}>${button || html`<span class="dim">–</span>`}</td>`;
    });
    return html`<tr key=${r.key}><th class="db-key" title=${r.key}><span>${r.name}</span></th>${cells}</tr>`;
  });
  const total = html`<tr class="db-total"><th class="db-key">Total</th>${report.arms.map((a) => html`<td key=${a.letter}>
    <b>${report.verdicts.find((v) => v.arm === a.letter)?.score ?? '–'}</b><span class="dim">/${max}</span></td>`)}</tr>`;
  const legend = html`<details class="db-rubric" open><summary>What the scores mean</summary><dl>${report.rubric.map((r) => html`<div key=${r.key}><dt>${r.name}</dt>
    <dd>${(r.scale || []).map((v) => html`<span key=${v}><b>${v}</b> ${r.labels?.[v] ?? ''}</span>`)}</dd></div>`)}</dl></details>`;
  return html`<div class="db-scroll db-scores-wrap"><table class="db-matrix db-scores"><thead>${head}</thead><tbody>${rows}${total}</tbody></table>${legend}
    ${!report.rubric.length && html`<div class="empty">${report.state === 'missing' ? 'No verdict yet' : 'No rubric in the report'}</div>`}</div>`;
}

function Evidence({ s, report, phone, onClose, onHunk, onQuote }) {
  const d = s.derby, cell = d.cell;
  const arm = report.arms.find((a) => a.letter === cell.arm);
  const score = report.scores.find((x) => x.arm === cell.arm && x.criterion === cell.criterion);
  const criterion = report.rubric.find((r) => r.key === cell.criterion) || { key: cell.criterion, name: cell.criterion, scale: [], labels: {} };
  const patches = s.derbyPatches;
  const ev = useMemo(() => (score && arm ? evidenceView(score, report, patches) : null), [score, report, patches, arm]);
  const hunk = ev?.kind === 'hunk';
  useEffect(() => { if (hunk) fetchPatch(d.node, cell.arm); }, [report, hunk, d.node, cell.arm]);
  if (!arm) return null;
  const close = html`<button class="ib" aria-label="Close evidence" onClick=${onClose}><${Icon} n="x" /></button>`;
  const title = html`<header class="db-overlay-head"><h3><b class="db-letter" style=${{ '--arm': armColor(report, arm.letter) }}>${arm.letter}</b> ${criterion.name}</h3>${close}</header>`;
  let body;
  if (!score || !ev) body = html`<div class="empty">No score for this cell</div>`;
  else {
    const snippet = ev.binary ? html`<div class="dim">Binary file — its contents are not shown in the patch</div>`
      : ev.snippet ? html`<pre class="db-snippet">${ev.snippet.map((l) => html`<div key=${(l.newNo ?? 'o' + l.oldNo) + l.kind} class=${'dl ' + l.kind}>
          <i>${l.newNo ?? l.oldNo ?? ''}</i><span><b>${PREFIX[l.kind]}</b>${l.text || ' '}</span></div>`)}</pre>`
      : patches[arm.letter]?.error ? html`<div class="err" role="alert">${patches[arm.letter].error}</div>`
      : patches[arm.letter]?.text != null ? html`<div class="dim">No lines in that range of the patch</div>`
      : html`<div class="dim">Loading patch…</div>`;
    const detail = ev.kind === 'metric'
      ? html`<div class="db-ev"><span class="db-ev-kind">Metric</span><code>${ev.key}</code><b>= ${ev.metric.display}</b>
          ${ev.metric.title && ev.metric.value != null && html`<span class="dim">${ev.metric.title}</span>`}</div>`
      : ev.kind === 'hunk'
      ? html`<div class="db-ev"><span class="db-ev-kind">Hunk</span><code>${ev.label}</code>${snippet}
          <button class="btn" disabled=${!ev.anchored} onClick=${() => onHunk({ arm: arm.letter, file: ev.file, lines: ev.lines })}><${Icon} n="logs" s=${12} /> Open in Code</button></div>`
      : ev.kind === 'quote'
      ? html`<div class="db-ev"><span class="db-ev-kind">Quote · ${ev.tier}</span><blockquote>${ev.quote}</blockquote>
          ${ev.start != null && html`<button class="btn" onClick=${() => onQuote({ arm: arm.letter, id: 's:' + cell.criterion, start: ev.start, end: ev.end, text: ev.quote, match: ev.tier })}>Show in report</button>`}</div>`
      : html`<div class="db-ev"><span class="db-ev-kind">No anchor</span></div>`;
    body = html`<div class="db-ev-body">
      <div class="db-ev-score"><b>${score.score}</b><span>${criterion.scale.length ? `of ${Math.max(...criterion.scale)}` : ''}</span><span>${criterion.labels?.[score.score] ?? ''}</span></div>
      ${detail}${score.note && html`<p class="db-ev-note">${score.note}</p>`}
      ${!ev.anchored && html`<div class="unanchored">⚠ Not anchored: this reference was not found in the arm's work</div>`}
    </div>`;
  }
  return html`<div class="db-scrim" onClick=${onClose} />
    <aside class=${'db-drawer' + (phone ? ' sheet' : '')} role="dialog" aria-label="Score evidence">${title}${body}</aside>`;
}

function ReportPane({ s, report, arm, phone, onClose }) {
  const focus = s.derby.report;
  const aimed = focus?.start != null && focus?.end != null;
  const ranges = useMemo(() => quoteRanges(report, arm.letter), [report, arm.letter]);
  const runs = useMemo(() => segments(arm.output || '', aimed ? [{ ...focus, kind: 'shared' }] : ranges), [arm.output, ranges, focus, aimed]);
  const body = useRef();
  useLayoutEffect(() => {
    const el = body.current, mark = el?.querySelector(aimed ? '[data-focus]' : 'mark');
    if (!el) return;
    el.scrollTop = 0;
    if (mark) el.scrollTop += mark.getBoundingClientRect().top - el.getBoundingClientRect().top - (el.clientHeight - mark.getBoundingClientRect().height) / 2;
  }, [arm.letter, arm.output, focus]);
  const marks = runs.map((run) => {
    if (!run.id) return run.text;
    const on = aimed && run.id === focus.id;
    return html`<mark class=${'kind-' + run.kind + (on ? ' db-focus' : '')} data-focus=${on ? '' : undefined} title=${run.id}>${run.text}</mark>`;
  });
  const back = phone && html`<button class="ib" aria-label="Back" onClick=${onClose}><${Icon} n="chevL" /></button>`;
  const unfound = focus?.match === 'none' && html`<blockquote class="db-unfound"><b>Quote not found in output</b>${focus.text}</blockquote>`;
  return html`<section class="db-overlay" aria-label=${`Arm ${arm.letter} final report`}>
    <header class="db-overlay-head">${back}
      <h3><b class="db-letter" style=${{ '--arm': armColor(report, arm.letter) }}>${arm.letter}</b> ${arm.id} <span class="dim">${armTitle(arm)} · final report</span></h3>
      <button class="ib" aria-label="Close report" onClick=${onClose}><${Icon} n="x" /></button></header>
    ${unfound}<pre class="db-report-body" ref=${body} tabindex="0">${marks}</pre>
  </section>`;
}

function Timeline({ s, report, phone }) {
  const snap = s.snap, live = snap?.status === 'running';
  const tick = useNow(live);
  const nowS = () => (tick ? Math.floor(tick / 1000) : nowSecs());
  const model = timelineModel(report.arms, snap, live ? nowS() : snap?.updated_at ?? snap?.created_at ?? nowSecs());
  const win = Math.max(60, model.t1 - model.t0) * 1.04;
  const step = TICKS.find((x) => win / x <= 10) || 3600;
  const pct = (elapsed) => `${(elapsed / win) * 100}%`;
  const at = (timestamp) => pct(timestamp - model.t0);
  const ticks = Array.from({ length: Math.floor(win / step) + 1 }, (_, i) => i * step);
  const open = (arm) => { if (phone) openPhoneNode(arm.id); else { closeDerby(); focusNode(arm.id); } };
  const phase = (key, from, to, cls, title) => (from != null && to > from
    ? html`<div key=${key} class=${cls} title=${title} style=${{ left: at(from), width: pct(Math.max(1, to - from)) }} />` : null);
  const lane = ({ arm, attempts, nudges }) => html`<div key=${arm.letter} class="db-lane">
    ${attempts.map((a) => [
      phase('q' + a.i, a.queuedAt, a.start, 'bar st-queued', 'queued'),
      html`<button key=${'e' + a.i} class=${'bar st-' + a.status} title=${`#${a.i + 1} · ${fmtSecs(Math.max(0, a.execEnd - a.start))} · ${a.verdict} — open ${arm.id}`}
        style=${{ left: at(a.start), width: pct(Math.max(1, a.execEnd - a.start)) }} onClick=${() => open(arm)}><span>#${a.i + 1}</span></button>`,
      phase('s' + a.i, a.execEnd, a.end, 'bar st-supervising', 'supervising'),
    ])}
    ${nudges.map((t, i) => html`<i key=${i} class="nudge" style=${{ left: at(t) }} title="watchdog intervention" />`)}
  </div>`;
  const present = [...new Set(model.lanes.flatMap((l) => l.attempts.map((a) => a.status)))];
  const legend = html`<div class="db-tl-legend">${present.map((k) => html`<span key=${k} class="row-in"><i class=${'dot st-' + k} /> ${STATUS[k]?.label || k}</span>`)}
    <span class="row-in"><i class="db-nudge-key" /> watchdog nudge</span></div>`;
  const names = html`<div class="db-tl-names"><div class="tl-hd">Arm (${model.lanes.length})</div>${model.lanes.map(({ arm, attempts }) => html`<div key=${arm.letter} class="tl-n">
      <b class="db-letter" style=${{ '--arm': armColor(report, arm.letter) }}>${arm.letter}</b><span class="db-tl-id" title=${arm.id}>${arm.id}</span><small class="dim">${attempts.length}</small></div>`)}</div>`;
  const body = html`<div class="db-tl-scroll"><div class="db-tl-body">
      <div class="tl-hd tl-ticks">${ticks.map((t) => html`<span key=${t} style=${{ left: pct(t) }}>${clock(t)}</span>`)}</div>
      ${ticks.map((t) => html`<i key=${t} class="tl-grid" style=${{ left: pct(t) }} />`)}
      ${model.lanes.map(lane)}
      ${live && html`<i class="tl-now" style=${{ left: at(nowS()) }}><b>${clock(Math.max(0, nowS() - model.t0))}</b></i>`}
    </div></div>`;
  const none = !model.lanes.some((l) => l.attempts.length);
  return html`<div class="db-tl-wrap">${none ? html`<div class="empty">No attempt spans in the snapshot yet</div>` : html`<div class="db-tl">${names}${body}</div>`}${legend}</div>`;
}

export function Derby({ s, phone = false }) {
  const d = s.derby, n = runNode(s, d.node);
  const root = useRef();
  const change = (patch) => S.derby && set({ derby: { ...S.derby, ...patch } });
  const back = () => {
    if (S.derby?.apply) return change({ apply: null });
    if (S.derby?.report) return change({ report: null });
    if (S.derby?.cell) return change({ cell: null });
    if (phone) phoneBack(); else closeDerby();
  };
  useLayoutEffect(() => { const dialog = root.current; dialog.showModal(); return () => dialog.close(); }, []);
  useEffect(() => {
    if (n) fetchDerby(d.node);
    else if (s.snap) closeDerby();
  }, [s.runId, d.node, n?.status, n?.turns?.length ?? n?.turns_count, n?.derby?.turn]);
  const report = useMemo(() => normalizeReport(s.derbyData), [s.derbyData]);
  const tab = DERBY_TABS.some(([key]) => key === d.tab) ? d.tab : 'overview';
  const jump = ({ arm, file, lines }) => {
    let pair = pairWith(d.arm || deltaStrip(report.delta)?.pair, arm, report.arms.map((a) => a.letter));
    if (phone) pair = [arm, ...pair.filter((other) => other !== arm)];
    change({ cell: null, report: null, apply: null, tab: 'code', file, arm: pair, jump: { arm, file, lines, at: Date.now() } });
  };
  const quote = ({ arm, id, start, end, text, match }) => {
    const output = report.arms.find((a) => a.letter === arm)?.output || '';
    const item = { arm, id, start: start ?? null, end: end ?? null, text: text || '', match: match || 'exact' };
    const found = item.start != null && item.end != null && segments(output, [item]).some((run) => run.id === id);
    change({ apply: null, report: found ? item : { ...item, start: null, end: null, match: 'none' } });
  };
  const textCompare = () => { openDerbyCompare(d.node); if (phone) pushPhone({ v: 'analysis', node: d.node }); };
  const views = {
    overview: () => html`<${Overview} s=${s} report=${report} phone=${phone} />`,
    metrics: () => html`<${Metrics} report=${report} />`,
    code: () => html`<${Code} s=${s} report=${report} phone=${phone} />`,
    approaches: () => html`<${Approaches} report=${report} onHunk=${jump} onQuote=${quote} />`,
    scores: () => html`<${Scores} s=${s} report=${report} />`,
    timeline: () => html`<${Timeline} s=${s} report=${report} phone=${phone} />`,
  };
  const chips = (report?.arms || []).map((arm) => {
    const live = s.snap?.nodes?.[arm.id], status = live?.status || arm.status;
    return html`<button key=${arm.letter} class="db-chip" style=${{ '--arm': armColor(report, arm.letter) }} title=${`Open the final report of ${arm.id}`}
      onClick=${() => change({ report: { arm: arm.letter } })}><b class="db-letter">${arm.letter}</b>${arm.id}<i class=${'dot st-' + status} title=${status} /><small>${armLine(arm, live)}</small></button>`;
  });
  const tabs = html`<nav class="db-tabs" aria-label="Derby views">${DERBY_TABS.map(([key, label]) => html`<button key=${key} aria-current=${tab === key ? 'page' : undefined}
    class=${tab === key ? 'on' : ''} onClick=${() => change({ tab: key, cell: null, report: null, apply: null })}>${label}</button>`)}</nav>`;
  const armOf = (letter) => report?.arms.find((a) => a.letter === letter);
  const evidence = d.cell && armOf(d.cell.arm) && html`<${Evidence} s=${s} report=${report} phone=${phone} onClose=${() => change({ cell: null })} onHunk=${jump} onQuote=${quote} />`;
  const reportPane = d.report && armOf(d.report.arm) && html`<${ReportPane} s=${s} report=${report} arm=${armOf(d.report.arm)} phone=${phone} onClose=${() => change({ report: null })} />`;
  const phoneBackBtn = phone && html`<button class="ib" aria-label="Back" onClick=${back}><${Icon} n="chevL" /></button>`;
  const closeBtn = !phone && html`<button class="ib" aria-label="Close derby" onClick=${back}><${Icon} n="x" /></button>`;
  const error = s.derbyError && html`<div class="db-banner" role="alert">${s.derbyError} <button class="btn" onClick=${() => fetchDerby(d.node)}>Retry</button></div>`;
  const invalid = report?.state === 'invalid' && html`<div class="db-banner" role="alert">The judge's zori-derby block did not validate: ${report.error || 'invalid block'}</div>`;
  return html`<dialog ref=${root} class="db-window" aria-label=${'Derby · ' + d.node}
    onCancel=${(e) => { e.preventDefault(); back(); }}
    onKeyDown=${(e) => { if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); back(); } }}>
    <header class="db-head">${phoneBackBtn}
      <h2><${Icon} n="derby" /> Derby <span>· ${d.node}</span></h2>
      <div class="db-chips">${chips}</div>
      ${!!report?.unanchored && html`<span class="unanchored" title="Anchors the server could not resolve">⚠ ${report.unanchored} unanchored</span>`}
      ${report?.fixes?.max ? html`<span class="dim" title="Fix rounds the gate sent to the judge">↻ ${report.fixes.sent}/${report.fixes.max}</span>` : null}
      <button class="btn" disabled=${!report} title="The same sources in the text compare window" onClick=${textCompare}><${Icon} n="compare" s=${12} /> Text compare</button>
      ${closeBtn}
    </header>
    ${error}${invalid}
    ${!report && !s.derbyError && html`<p class="pad">Loading derby…</p>`}
    ${report && [tabs, html`<main class="db-body">${views[tab]()}${evidence}${reportPane}</main>`]}
  </dialog>`;
}
