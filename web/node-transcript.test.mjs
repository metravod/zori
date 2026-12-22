// Run: node web/node-transcript.test.mjs
// Pure transcript derivations: stamps, system notes, folding, the failure
// card's stderr window, header metrics, the transcript view model and the
// composer state machine. DOM-coupled parts (clipboard, scroll follow) are
// not exercised here.
import {
  FOLD_CHARS, STDERR_CHARS, STDERR_LINES,
  stamp, lineCount, systemNote, previewOf, stderrView, atBottom,
  nodeMetrics, attemptNote, transcriptView, composerState,
} from './node-transcript.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

const H = 3600;
const t = (h, m = 0, s = 0) => h * H + m * 60 + s; // seconds since midnight UTC — fine for format checks

// ── stamps ────────────────────────────────────────────────────────────────
eq('stamp of nothing', [stamp(null), stamp(undefined), stamp('x'), stamp(NaN)], ['', '', '', '']);
{
  const ts = 1733000000, d = new Date(ts * 1000);
  const pad = (k) => String(k).padStart(2, '0');
  eq('stamp is HH:MM:SS local', stamp(ts), [d.getHours(), d.getMinutes(), d.getSeconds()].map(pad).join(':'));
  eq('compact stamp drops seconds', stamp(ts, true), [d.getHours(), d.getMinutes()].map(pad).join(':'));
  ok('stamp pads single digits', /^\d{2}:\d{2}:\d{2}$/.test(stamp(t(3, 4, 5))));
}

// ── small text helpers ────────────────────────────────────────────────────
eq('lineCount', [lineCount(''), lineCount('a'), lineCount('a\nb'), lineCount('a\nb\n')], [1, 1, 2, 3]);
eq('systemNote splits the [who] prefix', systemNote('[watchdog] deadline +60s'), { label: 'watchdog', text: 'deadline +60s' });
eq('systemNote zori', systemNote('[zori] note'), { label: 'zori', text: 'note' });
eq('systemNote plain', systemNote('just text'), { label: '', text: 'just text' });
eq('previewOf strips markdown noise', previewOf('## Plan\n\n**bold** `code` rest'), 'Plan');
eq('previewOf falls to first line', previewOf('\n\nfirst `thing`\nsecond'), 'first thing');

// ── stderr window ─────────────────────────────────────────────────────────
{
  const none = stderrView({ stderr: '' });
  eq('no stderr', [none.text, none.excerpt, none.lines, none.hidden, none.truncated], ['', '', 1, 0, 0]);
  const short = stderrView({ stderr: 'one\ntwo' });
  eq('short stderr shown whole', [short.excerpt, short.lines, short.hidden, short.truncated], ['one\ntwo', 2, 0, 0]);
  const long = stderrView({ stderr: Array.from({ length: STDERR_LINES + 4 }, (_, i) => `line ${i}`).join('\n') });
  eq('long stderr folds after the line budget', [long.lines, long.hidden], [STDERR_LINES + 4, 4]);
  const huge = stderrView({ stderr: 'x'.repeat(STDERR_CHARS + 10) });
  eq('huge stderr is capped by chars', [huge.excerpt.length, huge.truncated], [STDERR_CHARS, 10]);
}

// ── scroll tail ───────────────────────────────────────────────────────────
ok('at bottom within slop', atBottom({ scrollHeight: 1000, scrollTop: 970, clientHeight: 30 }));
ok('not at bottom', !atBottom({ scrollHeight: 1000, scrollTop: 100, clientHeight: 30 }));

// ── header metrics ────────────────────────────────────────────────────────
{
  const n = {
    turns: [{}, {}, {}],
    output: 'x'.repeat(2048),
    attempts: [{ started_at: 100, ended_at: 190 }, { started_at: 200, execution_ended_at: 260, ended_at: 280 }],
  };
  const m = nodeMetrics(n);
  eq('elapsed sums attempt execution spans', m.elapsed, '2m 30s');
  eq('turns counted', m.turns, 3);
  eq('size is the output', m.size, '2.0 KB');
  eq('live size falls back to streamed bytes', nodeMetrics({ turns: [], output: '', progress: { bytes: 512 } }).size, '512 B');
  eq('no attempts, no clock', nodeMetrics({ turns: [] }).elapsed, '—');
}

// ── attempt note ──────────────────────────────────────────────────────────
eq('single attempt hides the note', attemptNote({ attempts: [{}] }, {}), null);
{
  const note = attemptNote({ attempts: [{}, {}] }, {});
  eq('attempt count', note.text, '2 attempts');
  ok('default retry budget in the tooltip', note.title.includes('retry budget 1'));
  ok('task retry overrides the flow', attemptNote({ attempts: [{}, {}], task: { watchdog: { retry: 3 } } }, { watchdog: { retry: 2 } }).title.includes('retry budget 3'));
  ok('flow retry fills in for the task', attemptNote({ attempts: [{}, {}] }, { watchdog: { retry: 4 } }).title.includes('retry budget 4'));
}

// ── transcript view ───────────────────────────────────────────────────────
{
  const brief = 'audit the parser';
  const n = {
    status: 'done', task: { in: brief },
    turns: [
      { role: 'agent', text: 'short reply', ts: t(14, 1, 29) },
      { role: 'system', text: '[watchdog] extended deadline +60s', ts: t(14, 2, 10) },
      { role: 'agent', text: 'final words', ts: t(14, 3, 22) },
    ],
  };
  const v = transcriptView(n);
  eq('the brief leads as a human turn', [v.brief.kind, v.brief.role, v.brief.tag, v.brief.fold], ['brief', 'human', 'brief', false]);
  eq('turn numbers are 1-based padded', v.rows.map((r) => r.num), ['01', '02', '03']);
  eq('system row keeps the watchdog label', [v.rows[1].kind, v.rows[1].label, v.rows[1].text], ['system', 'watchdog', 'extended deadline +60s']);
  eq('last agent turn of a done node is the report', v.rows[2].kind, 'report');
  ok('short agent turns stay open', !v.rows[0].fold && v.rows[0].kind === 'turn');

  const long = 'x'.repeat(FOLD_CHARS + 1);
  const lv = transcriptView({ status: 'running', turns: [{ role: 'agent', text: long }, { role: 'agent', text: 'tail' }] });
  ok('long agent turns fold', lv.rows[0].fold);
  ok('a running node has no report', lv.rows[1].kind === 'turn');

  const rv = transcriptView({ status: 'done', turns: [{ role: 'agent', text: long }] });
  ok('the report never folds even when long', !rv.rows[0].fold && rv.rows[0].kind === 'report');

  const hv = transcriptView({ status: 'done', questions: [{ answer: 'use v2' }],
    turns: [{ role: 'human', text: 'use v2' }, { role: 'human', text: 'and lint it' }] });
  eq('human turns tag answer vs steer', [hv.rows[0].tag, hv.rows[1].tag], ['answer', 'steer']);

  const pv = transcriptView({ status: 'done', task: { in: 'x' }, turns: [{ role: 'agent', text: 'p' }] }, { planner: true });
  eq('planner chats relabel agent turns and skip the brief', [pv.brief, pv.rows[0].role], [null, 'planner']);

  const completed = { status: 'done', task: { in: 'Brief' }, output: 'Final result',
    turns: [{ role: 'human', text: 'Brief' }, { role: 'agent', text: 'Progress' }] };
  const phone = transcriptView(completed, { compact: true });
  eq('phone keeps the distinct final output and the original turn reference',
    phone.rows.map(r => [r.text, r.num]), [['Progress', '02'], ['Final result', undefined]]);
  eq('matching final turn appears once', transcriptView({ ...completed, output: 'Progress\n' },
    { compact: true }).rows.map(r => r.text), ['Progress']);
  const desktop = transcriptView(completed);
  eq('desktop removes only the exact initial assignment duplicate', desktop.rows.map(r => r.text), ['Progress']);
  eq('the assignment still leads exactly once', desktop.brief.text, 'Brief');
  eq('later repetitions of the assignment stay in the transcript',
    transcriptView({ ...completed, turns: [...completed.turns, { role: 'human', text: 'Brief' }] }).rows.map(r => r.text), ['Progress', 'Brief']);
  eq('whitespace-different text is not an exact duplicate',
    transcriptView({ ...completed, turns: [{ role: 'human', text: 'Brief ' }, completed.turns[1]] }).rows.map(r => r.text), ['Brief ', 'Progress']);
  eq('streaming does not append an earlier output', transcriptView({ ...completed, status: 'running' },
    { compact: true }).rows.map(r => r.text), ['Progress']);

  const nb = transcriptView({ status: 'running', task: { in: '  ' }, turns: [] });
  eq('a blank brief is not a turn', nb.brief, null);
}

// ── composer states ───────────────────────────────────────────────────────
{
  const q = { id: 'q1', text: 'which?' };
  const answered = composerState({ id: 'a', status: 'running' }, q, true);
  eq('a parked question is answer mode', answered.mode, 'answer');
  eq('answer label', answered.label, 'Answer');
  eq('answer aria label names the recipient', answered.aria, 'Answer to a');
  ok('answer placeholder names the node', answered.placeholder.includes('a'));
  const phoneAnswer = composerState({ id: 'a', status: 'running' }, q, true, true);
  eq('phone keeps the short placeholder', phoneAnswer.placeholder, '› answer');

  const steer = composerState({ id: 'a', status: 'done', session: {} }, null, true);
  eq('settled session steers', [steer.mode, steer.label], ['steer', 'Send & steer']);
  ok('steer hint mentions the session', steer.hint.includes('session'));

  const locked = composerState({ id: 'a', status: 'running' }, null, false);
  eq('running without a question locks', locked.mode, 'locked');
  ok('running lock explains itself', locked.placeholder.includes('settles'));

  const dead = composerState({ id: 'a', status: 'pending' }, null, false);
  eq('a node with no session stays locked', [dead.mode, dead.placeholder], ['locked', 'nothing to steer yet']);
}

// ── done ──────────────────────────────────────────────────────────────────
if (failed) { console.error(`node-transcript: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`node-transcript: ${passed} cases passed`);
