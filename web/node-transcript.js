// Node transcript: the node's conversation as full-width turn blocks in a
// role gutter, compact expandable watchdog lines, the promoted final report
// and the failure card. Derivations stay pure and exported for the unit
// suite; only the clipboard and the scroll follow need a DOM.
import { html, useState, useRef, useLayoutEffect } from './vendor/preact-htm.js';
import MD from './md.js';
import { Icon, dur, size, runSecs, firstLine } from './icons.js';
import { activityOf } from './canvas.js';
import { answer, toast } from './store.js';

// An agent turn longer than this folds to a one-line preview.
export const FOLD_CHARS = 900;
// The failure card shows the head of stderr: at most this many characters …
export const STDERR_CHARS = 4000;
// … and this many lines before it folds.
export const STDERR_LINES = 8;
// Pixels from the end that still count as reading the latest output.
const TAIL_SLOP = 32;
const RETRY_DEFAULT = 1;

const GLYPH = { human: '›', agent: '◆', planner: '◆', system: '·' };
const NAME = { human: 'you', planner: 'planner' };
const pad = (k) => String(k).padStart(2, '0');

// Wall-clock time of a transcript entry, in the operator's zone. `compact`
// (the phone screen) drops the seconds.
export function stamp(ts, compact = false) {
  if (ts == null) return '';
  const d = new Date(ts * 1000);
  if (Number.isNaN(d.getTime())) return '';
  const parts = [d.getHours(), d.getMinutes()];
  if (!compact) parts.push(d.getSeconds());
  return parts.map(pad).join(':');
}

export const lineCount = (s) => (String(s || '').match(/\n/g) || []).length + 1;

// A watchdog or zori note: its author and the text without the `[who]` prefix.
export function systemNote(text) {
  const m = /^\[(watchdog|zori)\]\s*/.exec(text || '');
  return m ? { label: m[1], text: text.slice(m[0].length) } : { label: '', text: text || '' };
}

// The one-line preview of a folded turn: its first line, without heading or
// emphasis marks that read as noise out of context.
export function previewOf(text) {
  return firstLine(text).replace(/^#{1,6}\s+/, '').replace(/\*\*|__|`/g, '');
}

// What the failure card shows of stderr.
export function stderrView(n) {
  const text = n.stderr || '';
  const excerpt = text.slice(0, STDERR_CHARS);
  const lines = lineCount(excerpt);
  return { text, excerpt, lines, hidden: Math.max(0, lines - STDERR_LINES), truncated: text.length - excerpt.length };
}

export const atBottom = ({ scrollHeight, scrollTop, clientHeight }) => scrollHeight - scrollTop - clientHeight <= TAIL_SLOP;

// Header figures. The size is the output, or what has streamed so far while
// the node is live — the figure the canvas card shows.
export function nodeMetrics(n) {
  const bytes = n.output?.length || n.output_len || n.progress?.bytes || 0;
  return {
    elapsed: dur(runSecs(n)),
    turns: n.turns?.length ?? n.turns_count ?? 0,
    size: size(bytes),
    attempts: n.attempts?.length ?? n.attempts_count ?? 0,
  };
}

// Attempts count every execution — first runs, watchdog retries and session
// resumes alike — so the header keeps the plain count; the tooltip adds the
// watchdog's from-scratch retry budget (task over flow, default 1).
export function attemptNote(n, flow) {
  const k = n.attempts?.length ?? n.attempts_count ?? 0;
  if (k < 2) return null;
  const retry = n.task?.watchdog?.retry ?? flow?.watchdog?.retry ?? RETRY_DEFAULT;
  return { text: `${k} attempts`, title: `${k} attempts so far, session resumes included · watchdog retry budget ${retry}` };
}

// Which turns render, and how. `rows` follows `n.turns` one to one, so a
// turn's number is its index in the transcript. The node's brief opens the
// transcript as the first "you" block unless `planner` is set (a chat node
// records its request as a real turn).
export function transcriptView(n, { planner = false } = {}) {
  const turns = n.turns || [];
  const lastAgent = turns.map((t) => t.role).lastIndexOf('agent');
  const brief = !planner && n.task?.in?.trim() ? { kind: 'brief', role: 'human', k: null, num: null, ts: null, tag: 'brief', md: false,
    text: n.task.in, fold: n.task.in.length > FOLD_CHARS } : null;
  const rows = turns.map((t, i) => {
    const base = { k: i, num: pad(i + 1), ts: t.ts, text: t.text || '', role: t.role === 'agent' && planner ? 'planner' : t.role };
    if (t.role === 'system') return { ...base, kind: 'system', ...systemNote(t.text) };
    if (t.role === 'human') return { ...base, kind: 'turn', tag: (n.questions || []).some((q) => q.answer != null && q.answer === t.text) ? 'answer' : 'steer', md: false, fold: false };
    // The last agent turn of a done node is its final report.
    const report = i === lastAgent && n.status === 'done';
    return { ...base, kind: report ? 'report' : 'turn', tag: null, md: true, fold: !report && base.text.length > FOLD_CHARS };
  });
  return { brief, rows };
}

// The composer for a node: answering a parked question, steering a settled
// session, or locked. `canSteer` is the existing canSteerNode rule.
export function composerState(n, q, canSteer, phone = false) {
  if (q) return { mode: 'answer', placeholder: phone ? '› answer' : `› answer ${n.id}…`, label: 'Answer', aria: `Answer ${n.id}`, hint: '⌘↵ to answer · or pick a chip above' };
  if (canSteer) return { mode: 'steer', placeholder: phone ? 'Steer this agent…' : '› steer the agent (continues its session)…', label: 'Send & steer', aria: `Steer ${n.id}`, hint: '⌘↵ to send · continues the agent’s session' };
  const running = n.status === 'running';
  return { mode: 'locked', placeholder: running ? 'working — steer once it settles' : 'nothing to steer yet', label: 'Send & steer', aria: `Steer ${n.id}`,
    hint: running ? 'steer unlocks once the node settles' : 'no session to steer yet' };
}

// Follow the end of a transcript: stay pinned while the operator reads the
// latest turn, and flag content that lands out of view instead of yanking the
// scroll position. `deps` are [node id, tab, content signature]. Returns
// `[away, { onScroll, jump }]`; `away` is true while unread content waits.
export function useFollowTail(ref, [id, tab, sig]) {
  const [away, setAway] = useState(false);
  const seen = useRef(null);
  const previous = seen.current;
  const reset = !previous || previous.id !== id || previous.tab !== tab;
  // Measure the old transcript before Preact commits the new rows. A snapshot
  // can arrive after a scroll but before the browser dispatches its event.
  const follow = !reset && previous.sig !== sig && tab === 'Transcript' && ref.current && atBottom(ref.current);
  useLayoutEffect(() => {
    seen.current = { id, tab, sig };
    const el = ref.current;
    if (!el) return;
    if (reset || follow) {
      el.scrollTop = tab === 'Transcript' ? el.scrollHeight : 0;
      setAway(false);
    } else if (tab === 'Transcript') setAway(true);
  }, [id, tab, sig]);
  const onScroll = () => {
    if (tab === 'Transcript' && ref.current && atBottom(ref.current)) setAway(false);
  };
  const jump = () => {
    ref.current?.scrollTo({ top: ref.current.scrollHeight, behavior: 'smooth' });
    setAway(false);
  };
  return [away && tab === 'Transcript', { onScroll, jump }];
}

// Markdown is re-rendered on every snapshot; cache it by source text.
const rendered = new Map();
function md(text) {
  let out = rendered.get(text);
  if (out == null) {
    if (rendered.size > 400) rendered.clear();
    rendered.set(text, out = MD.render(text));
  }
  return out;
}
const copy = async (text, done = 'Copied') => {
  try {
    if (!navigator.clipboard) throw new Error('clipboard unavailable');
    await navigator.clipboard.writeText(text);
    toast(done);
  } catch (e) { toast('Copy failed — clipboard is unavailable', 'warn'); }
};
const fmt = (k) => k.toLocaleString('en-US');

// One turn: role gutter, number and time, hover actions (copy as shown, copy
// the markdown, copy the turn reference, fold). A long turn folds to a
// preview until it is opened.
function TurnBlock({ row, n, compact = false }) {
  const [open, setOpen] = useState(!row.fold);
  const body = useRef();
  const folded = row.fold && !open, ref = `${n.id}#${row.num}`;
  const plain = !row.md, empty = !row.text.trim();
  const toggle = (e) => { e.stopPropagation(); setOpen(!open); };
  // "copy" is the text as shown: rendered for markdown turns, verbatim for
  // plain turns, in either fold state. The body is unmounted while folded.
  const shownText = () => {
    if (plain) return row.text;
    if (!folded && body.current) return body.current.innerText;
    const div = document.createElement('div');
    div.innerHTML = md(row.text);
    return div.innerText;
  };
  return html`<div class=${'turn role-' + row.role + (folded ? ' folded' : '')} id=${row.k == null ? undefined : `turn-${n.id}-${row.k}`}
      onClick=${folded ? () => setOpen(true) : undefined}>
    <div class="turn-head">
      <div class="turn-role"><span class="role-glyph" aria-hidden="true">${GLYPH[row.role]}</span>
        <span class=${'role-name' + (row.role === 'agent' && n.harness ? ' hz-' + n.harness : '')}>${NAME[row.role] || n.harness || 'agent'}</span>
        ${row.tag && html`<span class="turn-tag">${row.tag}</span>`}</div>
      <div class="turn-right">
        <span class="turn-ts">${[row.num && `#${row.num}`, stamp(row.ts, compact)].filter(Boolean).join(' · ')}</span>
        <span class="turn-actions">
          <button type="button" class="turn-act" title="Copy the text as shown" onClick=${(e) => { e.stopPropagation(); copy(shownText()); }}>copy</button>
          ${row.md && html`<button type="button" class="turn-act" title="Copy the markdown source" onClick=${(e) => { e.stopPropagation(); copy(row.text, 'Markdown copied'); }}>md</button>`}
          ${row.num && html`<button type="button" class="turn-act" title=${`Copy the turn reference ${ref}`} onClick=${(e) => { e.stopPropagation(); copy(ref, `${ref} copied`); }}>#${row.num}</button>`}
          ${row.fold && html`<button type="button" class="turn-act" title=${open ? 'Fold to a preview' : 'Show the whole turn'} onClick=${toggle}>${open ? 'fold' : 'expand'}</button>`}
        </span>
      </div>
    </div>
    ${folded
      ? html`<button type="button" class="turn-fold" aria-expanded="false" title="Show the whole turn">
          <${Icon} n="chevR" s=${11} /><span class="turn-preview">${previewOf(row.text) || 'empty reply'}</span>
          <span class="fold-chip">${size(row.text.length)} · ${lineCount(row.text)} lines</span></button>`
      : plain
        ? html`<div class="turn-body" ref=${body}>${row.text || html`<span class="dim">no text</span>`}</div>`
        : html`<div class="turn-body md" ref=${body} dangerouslySetInnerHTML=${{ __html: empty ? '<span class="dim">no reply</span>' : md(row.text) }} />`}
  </div>`;
}

// A watchdog or zori note: one compact line that opens to the whole note.
function SystemLine({ row, compact = false }) {
  const [open, setOpen] = useState(false);
  return html`<div class=${'turn role-system' + (open ? ' expanded' : '')}>
    <button type="button" class="sys-row" aria-expanded=${open} onClick=${() => setOpen(!open)}>
      <span class="role-glyph" aria-hidden="true">${GLYPH.system}</span>
      ${row.label && html`<b class=${row.label === 'watchdog' ? 'k-reason' : 'sys-label'}>${row.label}</b>`}
      <span class="sys-text">${firstLine(row.text) || 'note'}</span>
      <span class="turn-ts">${row.num && `#${row.num} · `}${stamp(row.ts, compact)}</span>
    </button>
    ${open && html`<pre class="sys-detail">${row.text}</pre>`}
  </div>`;
}

// A report card: the Output tab, or the promoted final report in the transcript.
export function Report({ text, title = 'FINAL REPORT', meta = null, final = false }) {
  return html`<div class=${'report' + (final ? ' final' : '')}>
    <div class="report-h"><${Icon} n="artifacts" s=${14} /> ${title}${meta && html`<span class="report-meta">${meta}</span>`}
      <button class="ib sm" title="Copy" onClick=${() => copy(text)}><${Icon} n="dup" s=${12} /></button></div>
    <div class="report-b md" dangerouslySetInnerHTML=${{ __html: md(text) }} /></div>`;
}

// Why the node failed: exit code, the head of stderr (it folds when long) and
// the rerun actions the caller passes.
export function FailureCard({ n, children = null }) {
  const [open, setOpen] = useState(false);
  const v = stderrView(n);
  const shown = open || !v.hidden ? v.excerpt : v.excerpt.split('\n').slice(0, STDERR_LINES).join('\n');
  return html`<div class="fail" role="alert">
    <div class="fail-h"><span class="fail-title"><${Icon} n="x" s=${12} w=${2.4} /> FAILED</span>
      ${n.exit_code != null && html`<span class="fail-exit">exit ${n.exit_code}</span>`}
      ${v.text && html`<button type="button" class="turn-act" title="Copy all stderr" onClick=${() => copy(v.text, 'stderr copied')}>copy stderr</button>`}</div>
    ${v.text && html`<pre class="fail-pre">${shown}</pre>
      ${(v.hidden > 0 || v.truncated > 0) && html`<div class="fail-fold">
        <span>${v.hidden > 0 && !open ? 'stderr excerpt' : 'stderr'} · ${v.truncated > 0 ? `${fmt(v.excerpt.length)} of ${fmt(v.text.length)} chars` : `${fmt(v.text.length)} chars`}</span>
        ${v.hidden > 0 && html`<button type="button" class="turn-act" onClick=${() => setOpen(!open)}>${open ? 'fold' : `show ${v.hidden} more lines`}</button>`}
      </div>`}`}
    ${children && html`<div class="fail-a">${children}</div>`}
  </div>`;
}

// The node's open question, pinned above the composer. A chip sends its
// answer at once; typed text goes through the composer in answer mode.
export function AskCard({ n, q }) {
  return html`<div class="ask-pin" role="region" aria-label=${`${n.id} asks`}>
    <div class="ask-h"><span class="ask-label"><${Icon} n="user" s=${13} /> ASK</span><span class="dim">${n.id} is waiting for your answer</span></div>
    <div class="ask-q">${q.text}</div>
    ${q.options?.length > 0 && html`<div class="opts">${q.options.map((o) => html`<button type="button" class="chip btn-chip" onClick=${() => answer(n.id, o, q.id)}>${o}</button>`)}</div>`}
  </div>`;
}

// `failActions` are rendered inside the failure card (the rerun menu); the
// analysis chat passes none. `compact` (the phone screen) shortens the stamps.
export function Transcript({ n, planner = false, failActions = null, compact = false }) {
  if (n.draft) return html`<div class="empty">Not run yet — write the brief, then ▶ Run.</div>`;
  const { brief, rows } = transcriptView(n, { planner });
  const lead = brief && html`<${TurnBlock} key="brief" row=${brief} n=${n} compact=${compact} />`;
  const live = n.status === 'running'
    && html`<div class="live-line"><span class="live-text"><i class="spin" /> ${n.progress?.activity || 'working…'}</span><span class="live-flag">live</span></div>`;
  if (!rows.length && n.status !== 'failed') return html`${lead}${live || html`<div class="empty">${activityOf(n)}</div>`}`;
  return html`${lead}
    ${rows.map((row) => row.kind === 'system' ? html`<${SystemLine} key=${row.k} row=${row} compact=${compact} />`
      : row.kind === 'report' ? html`<${Report} key=${row.k} final text=${row.text} meta=${`#${row.num} · ${stamp(row.ts, compact)}`} />`
      : html`<${TurnBlock} key=${row.k} row=${row} n=${n} compact=${compact} />`)}
    ${n.status === 'failed' && html`<${FailureCard} key="fail" n=${n}>${failActions}<//>`}
    ${live}`;
}
