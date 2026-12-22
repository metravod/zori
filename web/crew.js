// Team Chat and the attempt view share the console's dialogue primitives.
import { html, useEffect, useMemo, useRef, useState } from './vendor/preact-htm.js';
import { S, set, nodes, useNow, api, addNode, createCrew, showCrewChat, crewAction, crewPath,
  crewLive, toggleRecipient, validMemberId, syncCrew, openQuestions, focusNode, retryNodeDetail } from './store.js';
import { Icon, dur, nowSecs, size } from './icons.js';
import { Card, usageLabel } from './canvas.js';
import { TurnBlock, Transcript, Report, AskCard, Reply, stamp, useFollowTail, DialogueComposer,
  PhoneDrawer, ServerArtifactPreview, TranscriptSkeleton, DetailLoadError } from './node-transcript.js';
import { effectiveHuskies } from './husky.js';

const enc = encodeURIComponent;
const author = id => id === 'user' ? 'you' : id === 'system' ? id : '@' + id;
const invocations = s => s.crewCursor?.invocations || [];
const files = s => Object.values(s.crewCursor?.artifacts || {}).sort((a,b) => b.created_at - a.created_at);
const chains = s => s.snap?.crew?.active_chains || [];
const role = n => n.role || n.task?.role || n.harness;

// Only explicit selections route messages. Never parse arbitrary message text
// (including pasted mail addresses, code blocks or an agent's reply) into to[].
export function mentionAt(body, caret = body.length) {
  const m = body.slice(0, caret).match(/(?:^|\s)@([a-z0-9][a-z0-9_-]{0,39}|)$/);
  return m ? { start: caret - m[1].length - 1, end: caret, query: m[1] } : null;
}
export function address(draft, id, mention = null) {
  if (!validMemberId(id)) return draft;
  const body = mention ? draft.body.slice(0, mention.start) + draft.body.slice(mention.end) : draft.body;
  return { ...draft, body, to: [...new Set([...draft.to, id])] };
}
export function replyTo(draft, msg) {
  return { ...address(draft, msg.author), reply_to: msg.id };
}
export function messagePayload(draft, members) {
  const to = [...new Set(draft.to)], body = draft.body.trim();
  if (!to.length || !to.every(id => members.some(m => m.id === id) && validMemberId(id)) ||
      !body || new TextEncoder().encode(body).length > 16384) return null;
  return { to, body, ...(draft.reply_to && { reply_to: draft.reply_to }), new_session: !!draft.new_session };
}

function Composer({ s, members, input, phone }) {
  const d = s.crewCompose;
  const [mention, complete] = useState(null);
  const [picker, pick] = useState(false);
  const [index, highlight] = useState(0);
  const busy = useRef(false);
  const update = patch => set({ crewCompose: { ...S.crewCompose, ...patch } });
  const options = mention && d.body.slice(mention.start, mention.end) === '@' + mention.query ? members.filter(n => n.id.startsWith(mention.query)) : [];
  const payload = messagePayload(d, members);
  const quoted = d.reply_to && s.crewCursor?.messages.find(m => m.id === d.reply_to);
  const choose = id => {
    if (!mention) return;
    update(address(d, id, mention));
    complete(null);
    input.current?.focus();
    requestAnimationFrame(() => input.current?.setSelectionRange(mention.start, mention.start));
  };
  const send = async () => {
    if (!payload || busy.current || d.sending) return;
    busy.current = true;
    complete(null);
    const run = s.runId;
    update({ sending: true });
    const result = await crewAction('messages', payload);
    busy.current = false;
    if (S.runId !== run || !S.crewCompose.sending) return;
    if (result && S.crewCompose.body === d.body && S.crewCompose.reply_to === d.reply_to) {
      update({ body: '', reply_to: undefined, new_session: false, sending: false });
    } else update({ sending: false });
  };
  const onKey = e => {
    if (['ArrowLeft','ArrowRight','Home','End'].includes(e.key)) complete(null);
    if (options.length && ['ArrowDown','ArrowUp','Tab','Enter','Escape'].includes(e.key)) {
      e.preventDefault(); e.stopPropagation();
      if (e.key === 'Escape') complete(null);
      else if (e.key === 'Enter' || e.key === 'Tab') choose((options[index] || options[0]).id);
      else highlight((index + (e.key === 'ArrowDown' ? 1 : -1) + options.length) % options.length);
    } else if (!phone && !e.shiftKey && e.key === 'Enter') { e.preventDefault(); send(); }
  };
  const tooLong = new TextEncoder().encode(d.body.trim()).length > 16384;
  return html`<div class="steer crew-compose">
    ${quoted && html`<button class="crew-quote cut" onClick=${() => update({ reply_to: undefined })}>↩ ${author(quoted.author)} · ${quoted.body.slice(0, 60)} ×</button>`}
    <div class="crew-row crew-to"><span>To</span>
      ${d.to.map(id => html`<button class="crew-chip" key=${id} aria-label=${'Remove @' + id} onClick=${() => toggleRecipient(id)}>@${id} ×</button>`)}
      <button class="crew-chip" aria-label="Choose recipients" onClick=${() => { complete(null); pick(true); }}>+ @</button>
      <label><input type="checkbox" checked=${d.new_session} onChange=${e => update({ new_session: e.target.checked })} /> New session</label>
    </div>
    ${!d.to.length && html`<small>Choose a recipient with @ or ${phone ? 'Team' : 'a card'}.</small>`}
    ${tooLong && html`<small role="alert">Message exceeds 16 KiB.</small>`}
    ${options.length > 0 && html`<div class="crew-menu" role="listbox" aria-label="Mentions">
      ${options.map((n,i) => html`<button role="option" aria-selected=${index === i}
        onPointerDown=${e => e.preventDefault()} onClick=${() => choose(n.id)}>@${n.id} <small>${role(n)}</small></button>`)}</div>`}
    <${DialogueComposer} input=${input} value=${d.body} send=${send} disabled=${!payload || d.sending} onKey=${onKey}
      onText=${(body, caret) => { update({ body }); highlight(0); complete(mentionAt(body, caret)); }} />
    ${picker && html`<${PhoneDrawer} title="Choose recipients" close=${() => pick(false)}>
      <div class="crew-options">${members.map(n => html`<button aria-pressed=${d.to.includes(n.id)} onClick=${() => toggleRecipient(n.id)}>
        @${n.id} <small>${role(n)}</small></button>`)}
      <button class="btn pri" onClick=${() => pick(false)}>Done</button></div><//>`}
  </div>`;
}

export function artifactUrl(run, id) {
  return crewPath(run, 'artifacts/' + enc(id));
}
export function previewKind(file) {
  if (file.kind === 'diff' || /\.(diff|patch)$/i.test(file.name)) return 'diff';
  if (/\.md$/i.test(file.name)) return 'markdown';
  return /^(text\/|application\/(json|xml))/.test(file.mime) || /\.(txt|log|json|csv)$/i.test(file.name) ? 'text' : 'binary';
}
function FilePreview({ file, text }) {
  if (previewKind(file) === 'markdown') return html`<${Report} title=${file.name} text=${text} />`;
  if (previewKind(file) === 'diff') return html`<pre class="crew-diff">${text.split('\n').map(line =>
    html`<span class=${line.startsWith('@@') ? 'hunk' : line.startsWith('+') ? 'plus' : line.startsWith('-') ? 'minus' : ''}>${line + '\n'}</span>`)}</pre>`;
  return html`<pre>${text}</pre>`;
}
function FileList({ run, items, chips = false }) {
  const [file, open] = useState(null);
  const url = file && artifactUrl(run, file.id);
  return html`<div class=${chips ? 'crew-row' : 'crew-options crew-files'}>
    ${items.map(f => html`<button key=${f.id} class=${chips ? 'crew-chip' : ''} onClick=${() => open(f)} title=${f.description || f.name}>
      <${Icon} n="artifacts" /> ${f.name}
      ${!chips && html`<small>@${f.member} · ${f.attempt_nonce} · ${size(f.bytes)}</small>`}</button>`)}
    ${!chips && !items.length && html`<p class="empty">No artifacts yet.</p>`}
    ${file && html`<${PhoneDrawer} title=${file.name} close=${() => open(null)}>
      <a class="za-download" href=${url + '?download=1'} download=${file.name}><${Icon} n="download" /> Download · ${size(file.bytes)}</a>
      ${file.description && html`<p>${file.description}</p>`}
      ${previewKind(file) !== 'binary' && html`<${ServerArtifactPreview} key=${url} file=${{ ...file, url }}
        renderText=${text => html`<${FilePreview} file=${file} text=${text} />`} />`}
    <//>`}
  </div>`;
}

export function openAttempt(member, invocation, nonce) {
  if (!invocation && !nonce) return focusNode(member);
  set({ right: 'node', focusCanvas: false, sel: [member], nodeTabRequest: null,
    crewAttempt: { member, invocation, nonce } });
}
export function attemptUrl(run, request) {
  const query = request.nonce ? 'attempt=' + enc(request.nonce) : 'invocation=' + enc(request.invocation);
  return '/api/runs/' + enc(run) + '/nodes/' + enc(request.member) + '/details?' + query;
}
function useAttempt(s, request, version) {
  const [result, write] = useState(null);
  const [retry, refresh] = useState(0);
  const requested = useRef();
  const url = request && attemptUrl(s.runId, request);
  const instance = s.snap?.instance;
  // Keep attempt data isolated from the append-only All history cache.
  // Coalesce progress while a slow read is in flight. Keep displaying the
  // latest completed response until its replacement arrives.
  const worker = useRef();
  useEffect(() => {
    if (!url) return;
    let stale = false, busy = false;
    worker.current = async () => {
      if (busy) return;
      busy = true;
      try {
        let read;
        do {
          read = requested.current;
          const data = await api(url);
          if (!data.attempt || (request.nonce && data.attempt !== request.nonce) ||
              (!request.nonce && data.invocation?.id !== request.invocation)) throw new Error('Attempt unavailable');
          if (!stale) write({ url, instance, data });
        } while (!stale && read !== requested.current);
      } catch (e) {
        if (!stale) write({ url, instance, error: e.message });
      } finally { busy = false; }
    };
    return () => { stale = true; worker.current = null; };
  }, [url, instance]);
  useEffect(() => {
    requested.current = version;
    worker.current?.();
  }, [url, instance, version, retry]);
  return { ...(result?.url === url && result?.instance === instance ? result : {}), retry: () => refresh(retry + 1) };
}

function ExtraChannels({ data }) {
  return html`<div class="crew-channels">
    ${!!data.tool_calls?.length && html`<details><summary>Tool calls (${data.tool_calls.length})</summary>
      ${data.tool_calls.map(t => html`<details><summary>${t.title || t.kind || t.id} · ${t.status} ${t.exit_code != null && 'exit ' + t.exit_code}</summary><pre>${t.output}</pre></details>`)}</details>`}
    ${!!data.thoughts?.length && html`<details><summary>Thoughts (${data.thoughts.length})</summary>
      ${data.thoughts.map(t => html`<pre>${t.text}</pre>`)}</details>`}
  </div>`;
}
export function attemptNode(n, data) {
  const inv = data.invocation;
  return { id: n.id, task: {}, harness: inv?.harness || n.harness, model: inv?.model || n.model,
    status: inv?.status || data.status || 'done', progress: inv?.status === 'running' ? n.progress : null,
    turns: data.turns || [], output: data.output || '', stderr: data.stderr || inv?.error || '' };
}
export function CrewInspector({ s, phone, Editor, onCrewBack }) {
  const id = s.sel[0], n = nodes(s).find(m => m.id === id);
  const request = s.crewAttempt?.member === id ? s.crewAttempt : null;
  const attempts = invocations(s).filter(i => i.member === id && i.attempt_nonce).reverse();
  for (const span of [...(n?.attempts || [])].reverse()) {
    if (span.nonce && !attempts.some(i => i.attempt_nonce === span.nonce)) {
      attempts.push({ id: span.invocation_id || span.nonce, member: id, attempt_nonce: span.nonce, status: span.status || n.status });
    }
  }
  const inv = attempts.find(i => i.id === request?.invocation || i.attempt_nonce === request?.nonce);
  const result = useAttempt(s, request, inv && !crewLive(inv) ? inv.status : n?.detail_version);
  const active = request ? inv : invocations(s).find(i => i.member === id && crewLive(i) && i.status !== 'queued');
  const [tab, choose] = useState(n?.draft || s.nodeTabRequest?.tab === 'Brief' ? 'Settings' : 'Chat');
  useEffect(() => { if (s.nodeTabRequest?.tab === 'Brief') choose('Settings'); }, [s.nodeTabRequest]);
  const body = useRef();
  const data = request ? result.data : n;
  const [away, tail] = useFollowTail(body, [request?.nonce || request?.invocation || id, tab === 'Chat' ? 'Transcript' : tab,
    [data?.turns?.length, data?.output?.length, data?.tool_calls?.length].join('/')]);
  const back = () => { showCrewChat(); if (phone) onCrewBack?.(); };
  const memberFiles = files(s).filter(f => f.member === id && (!request || f.attempt_nonce === request.nonce || f.invocation_id === request.invocation));
  const byFile = new Map(memberFiles.map(f => [f.id, f]));
  for (const file of data?.artifacts || []) if (file.id) byFile.set(file.id, file);
  const error = request ? result.error : n?._detail_error;
  const loading = request ? !data : n?.detail_version && !n?._detail_loaded;
  return html`<div class=${'np crew-inspector ' + (phone ? 'np-phone' : 'np-inspector')}>
    <div class="crew-row crew-head"><button class="crew-link" onClick=${back}>← Team Chat</button><b class="cut">@${id}</b>
      ${active && crewLive(active) && html`<${Stop} inv=${active} />`}
      ${n && !n.draft && html`<button class="crew-link" onClick=${() => { back(); set({ crewCompose: address(S.crewCompose, id) }); }}>Message</button>`}</div>
    ${!n && !request ? html`<div class="empty">Choose a team member.</div>` : n?.draft
      ? html`<div class="zb-panel"><${Editor} n=${{ ...n, member: true }} /></div>`
      : html`<select class="inp crew-attempt" aria-label="Attempt" value=${inv?.id || request?.invocation || ''}
          onChange=${e => {
            const next = attempts.find(i => i.id === e.target.value);
            if (next) openAttempt(id, next.id, next.attempt_nonce);
            else focusNode(id);
          }}>
          ${n && html`<option value="">All history</option>`}
          ${attempts.map(i => html`<option selected=${inv?.id === i.id} value=${i.id}>Attempt ${i.attempt_nonce} (${i.id}) · ${i.status}</option>`)}
          ${request && !inv && html`<option selected value=${request.invocation}>Attempt ${request.nonce || request.invocation}</option>`}
        </select>
        <div class="tabs">${['Chat','Output','Artifacts', ...(n ? ['Settings'] : [])].map(t =>
          html`<button aria-pressed=${tab === t} class=${tab === t ? 'on' : ''} onClick=${() => choose(t)}>${t}</button>`)}</div>
        ${n && html`<div class="zb-panel" hidden=${tab !== 'Settings'}><${Editor} n=${{ ...n, member: true }} /></div>`}
        <div class="np-scroll" hidden=${tab === 'Settings'}>
          <div class=${'np-body' + (tab === 'Chat' ? ' np-log' : '')} ref=${body} onScroll=${tail.onScroll}>
            ${tab === 'Artifacts' ? html`<${FileList} run=${s.runId} items=${[...byFile.values()]} />`
              : error ? html`<${DetailLoadError} error=${error} onRetry=${request ? result.retry : () => retryNodeDetail(s.runId, id)} />`
              : loading ? html`<${TranscriptSkeleton} />`
              : tab === 'Chat' ? html`<${Transcript} key=${request?.nonce || id} n=${request ? attemptNode(n || { id }, data) : n} compact=${phone} />
                <${ExtraChannels} data=${data} />`
              : tab === 'Output' && html`<details><summary>Brief · prompt.txt</summary><pre>${data.prompt || (!request && n?.task.in) || 'No prompt'}</pre></details>
                ${data.output && html`<${Report} text=${data.output} title="output.md" />`}
                ${data.stderr && html`<details><summary>stderr</summary><pre>${data.stderr}</pre></details>`}
                <${FileList} run=${s.runId} items=${[...byFile.values()].filter(f => f.kind === 'diff' || f.kind === 'output')} chips />`}
          </div>
          ${away && html`<button class="np-jump" onClick=${tail.jump}>↓ new output</button>`}
        </div>`}
  </div>`;
}


function Stop({ inv, chain }) {
  const [busy, setBusy] = useState(false);
  const path = inv ? 'invocations/' + enc(inv.id) : 'chains/' + enc(chain.id);
  return html`<button class="crew-stop" disabled=${busy} onClick=${async () => {
    setBusy(true);
    await crewAction(path + '/stop');
    setBusy(false);
  }}>${inv ? 'Stop' : 'Stop chain'}</button>`;
}
function Work({ inv, chain, details }) {
  const tick = useNow(inv.status === 'running');
  const elapsed = inv.started_at && (inv.ended_at || Math.floor(tick / 1000) || nowSecs()) - inv.started_at;
  return html`<div class="crew-row crew-work">
    <button class="crew-link" disabled=${!inv.attempt_nonce} onClick=${() => details(inv.member, inv.id, inv.attempt_nonce)}>
      @${inv.member} · ${inv.paused_by_gate ? 'paused' : inv.status} ${elapsed > 0 && dur(elapsed)}</button>
    ${chain && html`<small>${chain.id} · ${chain.hops_used}/${chain.hops_limit}</small>`}
    <${Stop} inv=${inv} />${chain && html`<${Stop} chain=${chain} />`}
  </div>`;
}

export function messageFiles(msg, catalog, inv) {
  // output.md always exists in Files. The message's explicit artifact links
  // indicate truncation. Bytes alone cannot tell us the number of Unicode
  // characters, but a file of at most 1500 bytes always fits in full.
  const ids = new Set(msg.artifacts || []);
  // A say/ask may already be on screen when the invocation finishes and
  // publishes changes.diff. Its immutable message seq will not advance.
  for (const id of inv?.artifacts || []) {
    if (catalog[id]?.kind === 'diff') ids.add(id);
  }
  return [...ids].map(id => catalog[id]).filter(f =>
    f && !(f.kind === 'output' && f.bytes <= 1500));
}
function Message({ msg, s, inv, childrenInv, chain, details, reply, phone, parent }) {
  const mine = msg.author === 'user', system = msg.author === 'system';
  const metrics = msg.metrics ? { ...inv, ...msg.metrics } : inv;
  const nonce = msg.metrics?.attempt_nonce || inv?.attempt_nonce;
  const elapsed = metrics?.elapsed_secs ?? (inv?.ended_at && inv.started_at && inv.ended_at - inv.started_at);
  const targets = (msg.to || []).map(author).join(', ');
  const row = { author: author(msg.author), role: mine ? 'human' : system ? 'system' : 'agent',
    ts: msg.created_at, text: msg.body, md: !mine && !system, fold: false };
  const links = messageFiles(msg, s.crewCursor.artifacts, inv);
  const canReply = !mine && !system && Object.hasOwn(s.snap.nodes, msg.author);
  return html`<article class=${'crew-message' + (mine ? ' mine' : '') + (system ? ' system' : '')}>
    ${parent && html`<div class="crew-quote cut">↩ ${author(parent.author)} · ${parent.body.slice(0, 90)}</div>`}
    <div class="crew-route">${mine ? 'you · ' + stamp(msg.created_at, phone) : msg.kind} ${targets && '→ ' + targets}</div>
    <${TurnBlock} row=${row} n=${{ id: msg.author, harness: inv?.harness }} compact=${phone} />
    <div class="crew-foot">
      ${links.length > 0 && html`<${FileList} run=${s.runId} items=${links} chips />`}
      <div class="crew-row">
        ${metrics && html`<small>${[inv?.status || metrics.status, elapsed != null && dur(elapsed), usageLabel(metrics)].filter(Boolean).join(' · ')}</small>`}
        ${(msg.invocation || nonce) && html`<button class="crew-link" onClick=${() => details(inv?.member || msg.author, msg.invocation, nonce)}>Details</button>`}
        ${canReply && html`<button class="crew-link" onClick=${() => reply(msg)}>Reply</button>`}
        ${inv && crewLive(inv) && html`<${Stop} inv=${inv} />`}
        ${chain && !childrenInv.some(crewLive) && html`<${Stop} chain=${chain} />`}
      </div>
      ${childrenInv.map(i => crewLive(i) ? html`<${Work} key=${i.id} inv=${i} chain=${chain} details=${details} />`
        : (!i.result_message || i.error) && html`<div class="crew-row"><small>@${i.member} · ${i.status} ${i.error}</small>
          ${i.attempt_nonce && html`<button class="crew-link" onClick=${() => details(i.member, i.id, i.attempt_nonce)}>Details</button>`}</div>`)}
    </div>
  </article>`;
}

function Config({ s }) {
  const [busy, creating] = useState(false);
  const f = s.flow, locked = !!s.runId;
  const change = patch => set({ flow: { ...S.flow, ...patch } });
  return html`<form class="crew-config" onSubmit=${async e => {
    e.preventDefault();
    if (busy || locked) return;
    creating(true);
    try { await createCrew(); } finally { creating(false); }
  }}>
    <label>Team name<input class="inp" required disabled=${locked || busy} value=${f.name} placeholder="backend-squad"
      onInput=${e => change({ name: e.target.value })} /></label>
    <label>Working directory<input class="inp" required disabled=${locked || busy} value=${f.cwd || ''} autocapitalize="off" spellcheck="false"
      placeholder="/path/to/project" onInput=${e => change({ cwd: e.target.value })} /></label>
    <label>Default agent mode<select class="inp" disabled=${locked || busy} value=${f.permission_mode || 'bypass'}
      onChange=${e => change({ permission_mode: e.target.value })}>
      ${['bypass','default','accept-edits','plan'].map(m => html`<option value=${m}>${m}</option>`)}
    </select></label>
    <label>Max parallel<input class="inp" type="number" min="1" required disabled=${locked || busy} value=${f.crew?.max_parallel ?? f.max_parallel ?? 2}
      onInput=${e => { const max_parallel = Number(e.target.value); change({ max_parallel, crew: { ...f.crew, max_parallel } }); }} /></label>
    ${!locked && html`<button class="btn pri" type="submit" disabled=${busy || !f.name.trim() || !f.cwd?.trim()}>Create Crew</button>`}
    ${locked && html`<small>Team settings are fixed after creation. Edit individual members in Settings.</small>`}
  </form>`;
}
function Pause({ s }) {
  const paused = s.snap?.crew?.auto_paused;
  const [busy, wait] = useState(false);
  return html`<button class="btn" disabled=${busy || !s.snap?.crew} onClick=${async () => {
    wait(true);
    await crewAction('pause', { paused: !paused });
    wait(false);
  }}><${Icon} n=${paused ? 'play' : 'pause'} />${paused ? 'Resume' : 'Pause auto'}</button>`;
}
function StopAll({ s }) {
  const [busy, wait] = useState(false);
  const active = chains(s);
  if (!active.length) return null;
  return html`<button class="btn stop" disabled=${busy} onClick=${async () => {
    if (!confirm('Stop all active chains and queued work?')) return;
    wait(true);
    await Promise.all(active.map(c => crewAction('chains/' + enc(c.id) + '/stop')));
    wait(false);
  }}>Stop all</button>`;
}
export function CrewHeader({ s }) {
  const [config, show] = useState(false);
  const count = Object.keys(s.snap?.crew?.active_invocations || {}).length;
  return html`<header class="d-head crew-header">
    <div class="d-head-info"><div class="d-title"><span class="crew-label">CREW</span><b class="cut">${s.flow.name || 'New team'}</b></div>
      <div class="d-meta">${s.runId ? count + ' working · ' + s.conn : 'Draft'} · ${s.flow.tasks.length} members</div></div>
    <div class="crew-row">
      ${s.runId && s.right !== 'crew-chat' && html`<${Pause} s=${s} />`}
      ${s.runId && html`<${StopAll} s=${s} />`}
      <button class="btn" onClick=${() => s.runId ? show(true) : showCrewChat()}>Config</button>
      <button class="btn" data-panel-toggle="crew-chat" aria-pressed=${s.right === 'crew-chat'} onClick=${() => showCrewChat()}>Team Chat</button>
      <button class="ib" aria-label="Inbox" onClick=${() => set({ right: 'inbox', focusCanvas: false })}><${Icon} n="tray" />${openQuestions().length || ''}</button>
    </div>
    ${config && html`<${PhoneDrawer} title="Team configuration" close=${() => show(false)}><${Config} s=${s} /><//>`}
  </header>`;
}
export function memberChoices(s) {
  return [
    { label: 'From scratch', icon: 'plus', data: {} },
    ...effectiveHuskies(s.huskies, s.builtinHuskies).filter(h => !h.view).map(husky => ({
      label: 'Husky · ' + husky.name, icon: 'fleet', data: { husky } })),
    ...s.fleet.map(f => ({ label: f.harness + ' · ' + f.model, icon: 'star', data: f })),
  ];
}

function Team({ s, members, details }) {
  return html`<div class="crew-team zr-graph list-view">
    ${members.map(n => html`<${Card} key=${n.id} n=${n} spark=${s.spark[n.id]} flow onTap=${() => details(n.id)} />`)}
  </div>`;
}

export function TeamChat({ s, phone = false, onDetails }) {
  const [sheet, show] = useState(null);
  const input = useRef(), log = useRef();
  const tab = !phone && s.crewTab === 'Team' ? 'Chat' : s.crewTab;
  const members = nodes(s);
  const crew = s.snap?.crew, c = s.crewCursor;
  const messages = c?.messages || [];
  const work = invocations(s).filter(crewLive);
  for (const [member, active] of Object.entries(crew?.active_invocations || {})) {
    if (!work.some(i => i.id === active.id)) work.push({ ...active, member });
  }
  const byChain = new Map(chains(s).map(chain => [chain.id, chain]));
  const questions = openQuestions();
  const [away, tail] = useFollowTail(log, [s.runId, tab === 'Chat' ? 'Transcript' : tab,
    [messages.length, c?.invSeq, questions.length].join('/')]);
  const details = onDetails || openAttempt;
  const reply = msg => { set({ crewCompose: replyTo(S.crewCompose, msg) }); input.current?.focus(); };
  // Reuse rendered turns during typing, dragging and progress-only frames.
  const rows = useMemo(() => {
    const byId = new Map(invocations(s).map(i => [i.id, i]));
    const byMessage = new Map(messages.map(m => [m.id, m]));
    const triggered = new Map();
    for (const inv of invocations(s)) {
      if (!triggered.has(inv.trigger_message)) triggered.set(inv.trigger_message, []);
      triggered.get(inv.trigger_message).push(inv);
    }
    return messages.map(m => html`<${Message} key=${m.id} msg=${m} s=${s} phone=${phone} reply=${reply}
      inv=${byId.get(m.invocation)} chain=${byChain.get(m.chain_id)} childrenInv=${triggered.get(m.id) || []}
      parent=${byMessage.get(m.reply_to)} details=${details} />`);
  }, [phone, s.runId, s.flow.tasks, messages, c?.invocations, crew?.version, c?.loaded.artifacts]);
  const queued = Object.values(crew?.queues || {}).reduce((a,q) => a + q.length, 0);
  const add = () => show('Add member');
  const tabs = phone ? ['Chat','Team','Files'] : ['Chat','Files'];
  return html`<section class="np crew-chat">
    <header class="crew-row crew-head">
      <strong class="cut">${s.runId ? phone ? s.flow.name : 'Team Chat' : 'New Crew'}</strong>
      ${s.runId && html`<${Pause} s=${s} />`}
      ${phone ? html`<button class="ib" aria-label="Crew actions" onClick=${() => show('Crew actions')}>···</button>`
        : html`<button class="ib ph-x" aria-label="Close team chat" onClick=${() => set({ right: null })}><${Icon} n="x" /></button>`}
    </header>
    ${!s.runId ? html`<div class="np-body">
      <${Config} s=${s} />
      <button class="btn" onClick=${add}>+ Add member</button>
      ${phone && html`<${Team} s=${s} members=${members} details=${details} />`}
    </div>` : html`
      <div class=${'crew-auto' + (crew?.auto_paused ? ' paused' : '')} role="status">
        Auto-comm · ${!crew ? 'Connecting…' : crew.auto_paused ? 'PAUSED' : 'ON'} · ${queued} queued
        ${crew?.auto_paused && html`<small> Resume to release held work. You can still send messages.</small>`}
      </div>
      ${work.length > 0 && html`<div class="crew-working" aria-label="Who is working">
        ${work.map(i => html`<${Work} key=${i.id} inv=${i} chain=${byChain.get(i.chain_id)} details=${details} />`)}
      </div>`}
      <div class="tabs">${tabs.map(t => html`<button class=${tab === t ? 'on' : ''} aria-pressed=${tab === t} onClick=${() => set({ crewTab: t })}>
        ${t === 'Team' ? 'Team (' + members.length + ')' : t === 'Files' && !phone ? 'Artifacts' : t}</button>`)}</div>
      ${Object.entries(c?.errors || {}).map(([label,error]) => html`<${DetailLoadError} label=${label} error=${error} onRetry=${syncCrew} />`)}
      ${tab === 'Files' ? html`<div class="np-body"><${FileList} run=${s.runId} items=${files(s)} /></div>`
        : tab === 'Team' && phone ? html`<div class="np-body"><button class="btn" onClick=${add}>+ Add member</button><${Team} s=${s} members=${members} details=${details} /></div>`
        : html`<div class="np-scroll">
          <div class="np-body np-log crew-log" ref=${log} onScroll=${tail.onScroll}>
            ${!messages.length && html`<div class="empty">${!crew || c?.pending.messages ? 'Loading Team Chat…'
              : members.length ? 'Choose @members and send the first message.' : 'Add a member to start chatting.'}
              ${crew && !members.length && html`<button class="btn" onClick=${add}>+ Add member</button>`}</div>`}
            ${rows}
            ${questions.map(({ node, q }) => html`<div key=${node.id + q.id} class="crew-question">
              <${AskCard} n=${node} q=${q} /><${Reply} n=${node} q=${q} /></div>`)}
          </div>
          ${away && html`<button class="np-jump" onClick=${tail.jump}>↓ new messages</button>`}
        </div>
        <${Composer} s=${s} input=${input} members=${members} phone=${phone} />`}
    `}
    ${sheet && html`<${PhoneDrawer} title=${sheet} close=${() => show(null)}>
      ${sheet === 'Add member' ? html`<div class="crew-options">${memberChoices(s).map(item =>
        html`<button onClick=${() => { show(null); addNode(item.data); }}>${item.label}</button>`)}</div>`
        : html`<div class="crew-row"><button class="btn" onClick=${add}>+ Add member</button>
          <${StopAll} s=${s} /></div><${Config} s=${s} />`}
    <//>`}
  </section>`;
}
