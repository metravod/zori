import { html, useEffect, useLayoutEffect, useMemo, useRef, useState } from './vendor/preact-htm.js';
import { S, set, closeAnalysis, fetchCompare, sendAnalysisMessage, runNode } from './store.js';
import { canSteerNode, Transcript } from './panels.js';
import { phoneBack, pushPhone } from './phone.js';
import { Icon, dur, liveNode, runSecs } from './icons.js';
import MD from './md.js';

export function groupIdeas({ sources, ideas }) {
  const groups = [
    { key: 'shared', label: 'Shared by all', ideas: [] },
    { key: 'partial', label: 'Shared by some', ideas: [] },
    ...sources.map(({ id }) => ({ key: 'orphan:' + id, label: 'Only ' + id, ideas: [] })),
  ];
  const byKey = new Map(groups.map((group) => [group.key, group]));
  for (const idea of ideas) {
    const key = idea.kind === 'orphan' ? 'orphan:' + idea.quotes[0]?.source : idea.kind;
    byKey.get(key)?.ideas.push(idea);
  }
  groups[1].ideas.sort((a, b) => b.quotes.length - a.quotes.length);
  return groups.filter((group) => group.ideas.length);
}

// Offsets refer to raw JS strings, including markdown and surrogate pairs.
// Merge connected overlaps, choosing the earliest idea in report order.
export function segments(output, ranges) {
  const sorted = ranges.map((range, order) => ({ ...range, order }))
    .filter(({ start, end, match }) => match !== 'none' && Number.isInteger(start)
      && Number.isInteger(end) && start >= 0 && start < end && end <= output.length)
    .sort((a, b) => a.start - b.start || a.order - b.order);
  const merged = [];
  for (const range of sorted) {
    const last = merged.at(-1);
    if (!last || range.start >= last.end) merged.push(range);
    else {
      last.end = Math.max(last.end, range.end);
      if (range.order < last.order) Object.assign(last, { id: range.id, kind: range.kind, order: range.order });
    }
  }
  const runs = [];
  let pos = 0;
  for (const { start, end, id, kind } of merged) {
    if (pos < start) runs.push({ text: output.slice(pos, start) });
    runs.push({ text: output.slice(start, end), id, kind });
    pos = end;
  }
  if (pos < output.length) runs.push({ text: output.slice(pos) });
  return runs;
}

export function askText({ quote, source, question, output = !/ (analysis|chat)$/.test(source) }) {
  if (!quote) return question;
  const suffix = output ? ' output' : '';
  return quote.split('\n').map((line) => '> ' + line).join('\n')
    + '\n— from `' + source + '`' + suffix + '\n\n' + question;
}

export function metricsLine(source, live) {
  const { secs, turns, attempts } = source.metrics;
  const time = live?.started_at != null || live?.attempts?.length ? runSecs(live) : secs;
  const t = live?.turns?.length ?? live?.turns_count ?? turns, a = live?.attempts?.length ?? attempts;
  return `${dur(time)} · ${t} turn${t === 1 ? '' : 's'} · ${a} attempt${a === 1 ? '' : 's'}`;
}

function IdeaList({ report, active, choose }) {
  const groups = useMemo(() => groupIdeas(report), [report]);
  const move = (event) => {
    if (!['ArrowDown', 'ArrowUp'].includes(event.key)) return;
    const rows = [...event.currentTarget.querySelectorAll('button')];
    const next = rows.indexOf(event.target) + (event.key === 'ArrowDown' ? 1 : -1);
    event.preventDefault();
    rows[Math.max(0, Math.min(rows.length - 1, next))]?.focus();
  };
  return html`<nav class="analysis-list" aria-label="Ideas" onKeyDown=${move}>
    ${groups.map(({ key, label, ideas }) => html`<section key=${key}>
      <h3>${label} <span>${ideas.length}</span></h3>
      ${ideas.map((idea) => html`<button key=${idea.id} class="analysis-row" aria-pressed=${active === idea.id} onClick=${() => choose(idea.id)}>
        <span class=${'kind-' + idea.kind} aria-hidden="true">${{ shared: '●', partial: '◐', orphan: '○' }[idea.kind]}</span>
        <span>${idea.title}</span>
        <span class="coverage" aria-label=${idea.quotes.map((q) => q.source).join(', ')}>
          ${report.sources.map(({ id }) => html`<i title=${id} class=${idea.quotes.some((q) => q.source === id) ? 'filled' : ''} />`)}
        </span>${idea.quotes.some((q) => q.match === 'none') && html`<span class="unanchored" title="Quote not found">⚠</span>`}
      </button>`)}
    </section>`)}
    ${report.state === 'missing' && html`<p class="pad">No analysis yet · ${report.status}</p>`}
  </nav>`;
}

function SourcePane({ source, ranges, ideaId, onReport, onIdea }) {
  const body = useRef();
  const fragment = ideaId && ranges.find((range) => range.id === ideaId);
  const runs = useMemo(() => segments(source.output, fragment ? [fragment] : ranges), [source.output, ranges, fragment]);
  useLayoutEffect(() => {
    const el = body.current, mark = el?.querySelector('mark');
    if (mark && fragment) {
      el.scrollTop += mark.getBoundingClientRect().top - el.getBoundingClientRect().top
        - (el.clientHeight - mark.getBoundingClientRect().height) / 2;
    } else if (el) el.scrollTop = 0;
  }, [source.id, source.output, fragment?.id, fragment?.start, fragment?.end]);
  return html`<article class="analysis-pane">
    <header><b>${source.id}</b><span class="dim">${source.harness} · ${source.model || 'default model'}</span>
      ${fragment && html`<button class="btn" onClick=${() => onReport(source.id)}>Full report ↗</button>`}</header>
    ${fragment?.match === 'none' && html`<blockquote class="analysis-unfound" data-output="" data-source=${source.id}><b>Quote not found in output</b>${fragment.text}</blockquote>`}
    <pre ref=${body} data-output="" data-source=${source.id} tabindex="0" aria-label=${source.id + ' output'}>${runs.map((run) => {
      if (!run.id) return run.text;
      const choose = () => { if (!fragment && !window.getSelection()?.toString()) onIdea(run.id); };
      return html`<mark class=${'kind-' + run.kind} role=${fragment ? undefined : 'button'} tabindex=${fragment ? undefined : 0}
        onClick=${choose} onKeyDown=${(e) => { if (!fragment && ['Enter', ' '].includes(e.key)) { e.preventDefault(); onIdea(run.id); } }}>${run.text}</mark>`;
    })}</pre></article>`;
}

// A selection spanning different reports has no single source to attribute.
function useAskSelection(root) {
  const [selection, select] = useState(null);
  useEffect(() => {
    const changed = () => {
      const sel = window.getSelection(), quote = sel?.toString();
      if (!quote?.trim() || !sel.rangeCount) return select(null);
      const range = sel.getRangeAt(0), common = range.commonAncestorContainer;
      const el = common.nodeType === 1 ? common : common.parentElement;
      const origin = el?.closest('[data-source]');
      if (!origin || !root.current?.contains(origin)) return select(null);
      const rect = range.getBoundingClientRect();
      select({ quote, source: origin.dataset.source, output: origin.hasAttribute('data-output'),
        left: Math.max(8, Math.min(rect.left, innerWidth - 70)), top: Math.max(4, rect.top - 38) });
    };
    document.addEventListener('selectionchange', changed);
    return () => document.removeEventListener('selectionchange', changed);
  }, []);
  return selection;
}

function Composer({ n, chat, toggle, root, phone }) {
  const [question, setQuestion] = useState(''), [quote, attach] = useState(null);
  const [busy, setBusy] = useState(false), [error, setError] = useState('');
  const input = useRef(), transcript = useRef(), sending = useRef(false);
  const selection = useAskSelection(root);
  const parked = n.questions?.find((q) => !q.closed && q.answer == null);
  const enabled = canSteerNode(n, parked);
  const turns = n.turns?.length ?? n.turns_count ?? 0;
  useEffect(() => { if (transcript.current) transcript.current.scrollTop = transcript.current.scrollHeight; }, [chat, turns]);
  const send = async () => {
    if (!enabled || !question.trim() || sending.current) return;
    sending.current = true;
    setBusy(true); setError('');
    try {
      await sendAnalysisMessage(n.id, askText({ ...quote, question: question.trim() }), parked);
      setQuestion(''); attach(null);
    } catch (err) {
      setError(err.message);
    } finally {
      sending.current = false;
      setBusy(false);
    }
  };
  return html`<footer class="analysis-chat">
    <button class="analysis-chat-toggle" aria-expanded=${chat} onClick=${toggle}><${Icon} n=${chat ? 'chevD' : 'chevR'} /> Chat (${turns} ${turns === 1 ? 'turn' : 'turns'})</button>
    ${chat && html`<div class="analysis-transcript" data-source=${n.id + ' chat'} ref=${transcript}><${Transcript} n=${n} /></div>`}
    ${parked && html`<div class="analysis-question">${parked.text}</div>`}
    ${error && html`<div class="err" role="alert">${error}</div>`}
    ${selection && html`<button class="btn pri analysis-ask" style=${phone ? null : { position: 'fixed', left: selection.left, top: selection.top }}
      onPointerDown=${(e) => e.preventDefault()} onClick=${() => {
        attach(selection);
        window.getSelection()?.removeAllRanges();
        input.current?.focus();
      }}>Ask</button>`}
    ${quote && html`<div class="analysis-quote" title=${quote.quote}><b>${quote.source}</b> <span>${quote.quote}</span>
      <button class="ib" aria-label="Remove quote" onClick=${() => attach(null)}>×</button></div>`}
    <div class="row-in np-compose"><textarea class="inp ta" ref=${input} rows="1" aria-label=${parked ? 'Answer compare agent' : 'Ask the compare agent'}
      placeholder=${parked ? 'Answer the question…' : enabled ? 'Ask the compare agent…' : liveNode(n.status) ? 'Working — steer once it settles' : 'No session available to steer'}
      disabled=${!enabled || busy} value=${question} onInput=${(e) => setQuestion(e.target.value)}
      onKeyDown=${(e) => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) { e.preventDefault(); send(); } }} />
      <button class=${'btn pri' + (phone ? ' send-round' : '')} aria-label=${parked ? 'Send answer' : 'Send question'} disabled=${!enabled || busy || !question.trim()}
        onClick=${send}>${phone ? html`<${Icon} n="arrowUp" s=${18} />` : html`${parked ? 'Answer' : 'Send'} <kbd>⌘↵</kbd>`}</button></div>
  </footer>`;
}

export function Analysis({ s, phone = false }) {
  const a = s.analysis, report = s.analysisData, n = runNode(s, a.node);
  const root = useRef();
  const change = (patch) => set({ analysis: { ...S.analysis, ...patch } });
  const back = phone ? phoneBack : closeAnalysis;
  useLayoutEffect(() => {
    const dialog = root.current;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  useEffect(() => {
    if (n) fetchCompare(a.node);
    else closeAnalysis();
  }, [s.runId, a.node, n?.status, n?.turns?.length ?? n?.turns_count, n?.compare?.turn]);
  const idea = a.view === 'idea' && report?.ideas.find((item) => item.id === a.idea);
  const source = a.view === 'report' && report?.sources.find((src) => src.id === a.report);
  const selectIdea = (id) => {
    change({ idea: id, view: 'idea' });
    if (phone) pushPhone({ v: 'analysis', node: a.node, idea: id });
  };
  const openReport = (id) => {
    if (phone && a.idea) phoneBack();
    change({ view: 'report', idea: null, report: id });
  };
  const showList = () => {
    if (phone && a.idea) phoneBack();
    change({ idea: null, report: null, view: 'idea' });
  };
  const ranges = useMemo(() => {
    const bySource = new Map();
    for (const item of report?.ideas || []) {
      for (const quote of item.quotes) {
        if (!bySource.has(quote.source)) bySource.set(quote.source, []);
        bySource.get(quote.source).push({ ...quote, id: item.id, kind: item.kind });
      }
    }
    return bySource;
  }, [report]);
  const analysisHTML = useMemo(() => ({ __html: MD.render(report?.analysis) }), [report?.analysis]);
  const prose = report?.analysis && html`<div class="analysis-prose" data-source=${a.node + ' analysis'}
    dangerouslySetInnerHTML=${analysisHTML} />`;
  return html`<dialog ref=${root} class="analysis-window" aria-label=${'Compare · ' + a.node}
    onCancel=${(e) => { e.preventDefault(); back(); }}>
    <header class="analysis-head">
      ${phone && html`<button class="ib" aria-label="Back" onClick=${back}><${Icon} n="chevL" /></button>`}
      <h2><${Icon} n="compare" /> Compare <span>· ${a.node}</span></h2>
      <div class="analysis-metrics">${report?.sources.map((src) => {
        const live = s.snap?.nodes?.[src.id], status = live?.status || src.status;
        return html`<button key=${src.id} onClick=${() => openReport(src.id)}>
          <i title=${status} class=${'dot st-' + status} /><b>${src.id}</b> ${src.harness} · ${src.model || 'default model'}
          <small>${metricsLine(src, live)}</small></button>`;
      })}</div>
      ${!!report?.unanchored && html`<span class="unanchored">⚠ ${report.unanchored} unanchored</span>`}
      ${!phone && html`<button class="ib" aria-label="Close analysis" onClick=${back}><${Icon} n="x" /></button>`}
    </header>
    ${s.analysisError && html`<div class="analysis-error" role="alert">${s.analysisError} <button class="btn" onClick=${() => fetchCompare(a.node)}>Retry</button></div>`}
    ${report?.state === 'invalid' && html`<div class="analysis-error" role="alert">${report.error}</div>`}
    ${!report && !s.analysisError && html`<p class="pad">Loading analysis…</p>`}
    ${phone && html`<div class="tabs analysis-switch">
      <button class=${!source ? 'on' : ''} onClick=${showList}>Ideas</button>
      <button disabled=${!report?.sources.length} class=${source ? 'on' : ''} onClick=${() => openReport(a.report || report.sources[0].id)}>Reports</button></div>`}
    <main class="analysis-body">
      ${report && (!phone || (!source && !idea)) && html`<aside class="analysis-index"><${IdeaList} report=${report} active=${idea?.id} choose=${selectIdea} />${phone && prose}</aside>`}
      ${report && (!phone || idea || source) && html`<section class="analysis-field">
        ${(!phone || source) && html`<nav class="analysis-tabs" aria-label="Source reports">
          ${!phone && html`<button aria-pressed=${!source} onClick=${showList}>Ideas</button>`}
          ${report.sources.map(({ id }) => html`<button aria-pressed=${source?.id === id} onClick=${() => openReport(id)}>${id}</button>`)}
        </nav>`}
        ${source ? html`<${SourcePane} key=${source.id} source=${source} ranges=${ranges.get(source.id) || []} onIdea=${selectIdea} />` : idea
          ? html`<div class="analysis-fragments" key=${idea.id}><header><h2>${idea.title}</h2>${idea.summary && html`<p>${idea.summary}</p>`}</header>
            ${idea.quotes.map((q) => {
              const src = report.sources.find((item) => item.id === q.source);
              return src && html`<${SourcePane} key=${q.source} ideaId=${idea.id} source=${src} ranges=${ranges.get(src.id)} onReport=${openReport} />`;
            })}</div>` : prose}
      </section>`}
    </main>
    ${n && html`<${Composer} n=${n} chat=${a.chat} toggle=${() => change({ chat: !a.chat })} root=${root} phone=${phone} />`}
  </dialog>`;
}
