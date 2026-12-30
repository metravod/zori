import { html } from './vendor/preact-htm.js';

const P = {
  list: '<path d="M8 5h13M8 12h13M8 19h13M3 5h.3M3 12h.3M3 19h.3"/>',
  workflow: '<rect x="2" y="3" width="7" height="6" rx="2"/><rect x="15" y="15" width="7" height="6" rx="2"/><rect x="15" y="3" width="7" height="6" rx="2"/><path d="M9 6h6M5.5 9v5a4 4 0 0 0 4 4H15"/>',
  download: '<path d="M12 3v12m-5-5 5 5 5-5M4 15v4a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-4"/>',
  task: '<path d="M8 5H6a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2h-2M8 12h8M8 16h5"/><rect x="8" y="2" width="8" height="5" rx="2"/>',
  target: '<circle cx="12" cy="12" r="9.5"/><circle cx="12" cy="12" r="5.5"/><circle cx="12" cy="12" r="1" fill="currentColor"/>',
  history: '<path d="M3 5v5h5M3.4 10a9 9 0 1 1 1.5 7M12 7v5l3 2"/>',
  compose: '<path d="M12 4H6a3 3 0 0 0-3 3v11a3 3 0 0 0 3 3h11a3 3 0 0 0 3-3v-6M18 3a2.12 2.12 0 0 1 3 3l-9 9-4 1 1-4z"/>',
  sliders: '<path d="M3 7h3m6 0h9M3 17h9m6 0h3"/><circle cx="9" cy="7" r="3"/><circle cx="15" cy="17" r="3"/>',
  message: '<path d="M21 11.5a9 9 0 0 1-13 8L3 21l1.4-5A9 9 0 1 1 21 11.5Z"/>',
  runs: '<path d="M4 6h10M4 12h10M4 18h7"/><path d="M16 14l5 3-5 3z"/>',
  pipelines: '<circle cx="5" cy="6" r="2"/><circle cx="19" cy="18" r="2"/><circle cx="19" cy="6" r="2"/><path d="M7 6h10M5 8v4a6 6 0 0 0 6 6h6"/>',
  teams: '<circle cx="9" cy="7.5" r="3"/><path d="M3 20a6 6 0 0 1 12 0"/><circle cx="17" cy="8.5" r="2.2"/><path d="M16.5 13.5a4.8 4.8 0 0 1 4.5 4.8V20"/>',
  research: '<path d="M9 3h6M10 3v6.5L5.2 18.4A2 2 0 0 0 7 21h10a2 2 0 0 0 1.8-2.6L14 9.5V3"/><path d="M7.5 15h9"/>',
  pipelinePlus: '<circle cx="5.5" cy="6" r="2.2"/><circle cx="18" cy="6" r="2.2"/><circle cx="5.5" cy="18" r="2.2"/><path d="M7.7 6h8.1M5.5 8.2v7.6M17.5 14v7M14 17.5h7"/>',
  usersPlus: '<circle cx="7" cy="7.5" r="2.7"/><path d="M1.8 20a5.2 5.2 0 0 1 10.4 0"/><path d="M13.8 5.2a2.5 2.5 0 0 1 0 4.6"/><path d="M18.5 14v6.5M15.25 17.25h6.5"/>',
  fleet: '<rect x="6" y="6" width="12" height="12" rx="2"/><path d="M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4"/>',
  artifacts: '<path d="M14 3H6v18h12V7z"/><path d="M14 3v4h4"/>',
  timeline: '<path d="M3 6h9M7 12h12M5 18h8"/>',
  logs: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 9l3 3-3 3M12 15h5"/>',
  node: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M14 4v16"/>',
  planner: '<g stroke="none" fill="currentColor"><path d="M12 1.05 14.15 9.2 20.1 11.5 14.15 13.8 12 22.8 9.85 13.8 3.9 11.5 9.85 9.2Z"/><circle cx="21.3" cy="6.6" r="1.9"/></g><path fill="none" d="M7.4 14.1 C-5.4 27.5 24.8 14.5 22.35 6.56 C21.9 5.2 19.08 5.8 16.2 7.35" stroke="currentColor" stroke-width="1.65" stroke-linecap="round"/>',
  sparkles: '<path d="M12 3l1.8 5.2L19 10l-5.2 1.8L12 17l-1.8-5.2L5 10l5.2-1.8z"/><path d="M19 15l.8 2.2L22 18l-2.2.8L19 21l-.8-2.2L16 18l2.2-.8z"/>',
  inbox: '<path d="M6 16v-5a6 6 0 1 1 12 0v5l2 2H4z"/><path d="M10 21h4"/>',
  bell: '<path d="M18 8a6 6 0 1 0-12 0c0 7-3 8-3 8h18s-3-1-3-8"/><path d="M13.7 21a2 2 0 0 1-3.4 0"/>',
  arrowUp: '<path d="M12 19V5M6 11l6-6 6 6"/>',
  play: '<path d="M7 5l11 7-11 7z"/>', stop: '<rect x="6" y="6" width="12" height="12" rx="1"/>',
  refresh: '<path d="M20 11a8 8 0 1 0-2.3 5.7"/><path d="M20 4v7h-7"/>',
  compare: '<path d="M8 3v14M5 14l3 3 3-3M16 21V7M13 10l3-3 3 3"/>',
  derby: '<path d="M5 21V4"/><path d="M5 4h14l-3.5 5L19 14H5"/>',
  search: '<circle cx="11" cy="11" r="7"/><path d="M21 21l-5-5"/>', plus: '<path d="M12 5v14M5 12h14"/>', minus: '<path d="M5 12h14"/>',
  x: '<path d="M6 6l12 12M18 6L6 18"/>', check: '<path d="M5 12l5 5 9-10"/>',
  clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
  wrench: '<path d="M14.5 6.5a4 4 0 0 0 5 5L12 19a2.1 2.1 0 0 1-3-3z"/>',
  coin: '<circle cx="12" cy="12" r="9"/><path d="M15 9h-4a1.5 1.5 0 0 0 0 3h2a1.5 1.5 0 0 1 0 3H9M12 7v10"/>',
  tokens: '<ellipse cx="12" cy="6" rx="8" ry="3"/><path d="M4 6v6c0 1.7 3.6 3 8 3s8-1.3 8-3V6M4 12v6c0 1.7 3.6 3 8 3s8-1.3 8-3v-6"/>',
  chevL: '<path d="M15 6l-6 6 6 6"/>', chevR: '<path d="M9 6l6 6-6 6"/>', chevD: '<path d="M6 9l6 6 6-6"/>', chevU: '<path d="M6 15l6-6 6 6"/>',
  send: '<path d="M4 12l16-8-6 16-2-6z"/>', dup: '<rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V4H4v12h4"/>',
  warn: '<path d="M12 3l10 18H2z"/><path d="M12 10v5M12 18v.01"/>', pause: '<path d="M8 5v14M16 5v14"/>',
  ring: '<circle cx="12" cy="12" r="8"/>', star: '<path d="M12 3l2.7 5.6 6.3.9-4.5 4.4 1 6.1L12 17l-5.5 3 1-6.1L3 9.5l6.3-.9z"/>',
  gear: '<circle cx="12" cy="12" r="3"/><path d="M12 2v3M12 19v3M2 12h3M19 12h3M4.9 4.9L7 7M17 17l2.1 2.1M4.9 19.1L7 17M17 7l2.1-2.1"/>',
  folder: '<path d="M22 19V8a2 2 0 0 0-2-2h-7.6a1 1 0 0 1-.7-.3l-2.4-2.4A1 1 0 0 0 8 3H4a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2z"/>',
  branch: '<circle cx="6" cy="5" r="2"/><circle cx="6" cy="19" r="2"/><circle cx="18" cy="8" r="2"/><path d="M6 7v10M18 10c0 4-6 3-11 7"/>',
  link: '<path d="M10 14a4 4 0 0 0 5.7 0l3-3a4 4 0 0 0-5.7-5.7l-1 1M14 10a4 4 0 0 0-5.7 0l-3 3a4 4 0 0 0 5.7 5.7l1-1"/>',
  fit: '<path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5"/>', user: '<circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/>',
  steer: '<path d="M4 17l6-6 4 4 6-8"/><path d="M14 7h6v6"/>', grip: '<path d="M9 6h.01M15 6h.01M9 12h.01M15 12h.01M9 18h.01M15 18h.01"/>',
  undo: '<path d="M9 14L4 9l5-5"/><path d="M4 9h11a5 5 0 0 1 0 10h-3"/>', trash: '<path d="M4 7h16M10 11v6M14 11v6M6 7l1 13h10l1-13M9 7V4h6v3"/>',
  shield: '<path d="M12 3l7 3v5c0 4.5-3 8.5-7 10-4-1.5-7-5.5-7-10V6z"/>',
  lock: '<rect x="5" y="11" width="14" height="10" rx="2"/><path d="M8 11V7a4 4 0 0 1 8 0v4"/>',
  logout: '<path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><path d="M16 17l5-5-5-5"/><path d="M21 12H9"/>',
  pane: '<rect x="3" y="4" width="18" height="16" rx="3"/><path d="M9 4v16"/>',
  expand: '<path d="M9 4H4v5M15 4h5v5M4 15v5h5m6 0h5v-5"/>',
  steps: '<rect x="9" y="2.5" width="6" height="5.5" rx="1.6"/><rect x="2.5" y="16" width="6" height="5.5" rx="1.6"/><rect x="15.5" y="16" width="6" height="5.5" rx="1.6"/><path d="M12 8v4M5.5 16v-3a1 1 0 0 1 1-1h11a1 1 0 0 1 1 1v3"/>',
  space: '<rect x="3" y="3" width="18" height="18" rx="5"/><path d="m7.5 9 3 3-3 3m5 0h4"/>',
  tray: '<path d="M2.5 13 6 5h12l3.5 8v5a2 2 0 0 1-2 2h-15a2 2 0 0 1-2-2zM3 13h5l2 3h4l2-3h5"/>',
  timebar: '<path d="M3 5h7M7 10h8m-4 5h7m-2 5h5"/>',
  hourglass: '<path d="M6 2h12M6 22h12"/><path d="M8 2v3.5c0 3 8 4 8 6.5s-8 3.5-8 6.5V22"/><path d="M16 2v3.5c0 3-8 4-8 6.5s8 3.5 8 6.5V22"/>',
};
export const Icon = ({ n, s = 14, w = 1.8, cls = '' }) => html`<svg class=${'ic ' + cls} width=${s} height=${s} viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width=${w} stroke-linecap="round" stroke-linejoin="round" dangerouslySetInnerHTML=${{ __html: P[n] || '' }} />`;

export const STATUS = {
  done: { label: 'done', icon: 'check' }, running: { label: 'running', icon: 'ring' }, failed: { label: 'failed', icon: 'x' },
  stale: { label: 'stale', icon: 'clock' }, waiting: { label: 'waiting', icon: 'pause' }, pending: { label: 'pending', icon: 'clock' },
  queued: { label: 'queued', icon: 'clock' }, supervising: { label: 'supervising', icon: 'clock' },
  draft: { label: 'draft', icon: 'plus' }, skipped: { label: 'skipped', icon: 'minus' },
  stopped: { label: 'stopped', icon: 'stop' },
};
export const liveNode = (status) => ['pending', 'queued', 'running', 'supervising', 'waiting'].includes(status);
export const nowSecs = () => Math.floor(Date.now() / 1000);
// Seconds a node has spent running, across all its attempts.
export function runSecs(n, now = nowSecs()) {
  if (n.attempts?.length) return n.attempts.reduce((a, s) => a + ((s.execution_ended_at ?? s.ended_at ?? now) - s.started_at), 0);
  if (!n.started_at) return 0;
  return (n.finished_at && n.finished_at >= n.started_at ? n.finished_at : now) - n.started_at;
}
export const size = (b) => (!b ? '0 B' : b < 1024 ? `${b} B` : b < 1048576 ? `${(b / 1024).toFixed(1)} KB` : `${(b / 1048576).toFixed(1)} MB`);
export const firstLine = (s) => (s || '').split('\n').map((l) => l.trim()).find(Boolean) || '';
export const dur = (s) => (s == null || s <= 0 ? '—' : s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`);
export const clock = (s) => `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`;
export const MODE_BADGE = { 'accept-edits': 'accept-edits', plan: 'plan', default: 'no-bypass' };
export const nonBypassMode = (m) => (m && m !== 'bypass' ? m : null);
