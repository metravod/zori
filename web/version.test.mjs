// Run: node web/version.test.mjs
// The version chip: what it shows, and the update round trip through a restart.
import * as store from './store.js';
import { versionView, atStake } from './version.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

// ── what the chip shows ───────────────────────────────────
eq('nothing before the server answered', versionView(null), null);
eq('nothing for an empty answer', versionView({ version: null, phase: 'checking' }), null);
eq('plain version', versionView({ version: '0.5.0', phase: 'idle' }), { kind: 'plain', text: 'v0.5.0', title: 'Up to date' });
eq('checking keeps the version', versionView({ version: '0.5.0', phase: 'checking' }).title, 'Checking for updates…');
ok('a failed check names the error', versionView({ version: '0.5.0', phase: 'idle', error: 'github is down' }).title.includes('github is down'));
eq('a newer release is a link', versionView({ version: '0.5.0', phase: 'idle', latest: 'v0.5.1', available: true, can_update: true }),
  { kind: 'update', text: 'v0.5.0', to: '0.5.1', title: 'Update zori 0.5.0 → 0.5.1, then restart' });
const brew = versionView({ version: '0.5.0', phase: 'idle', latest: 'v0.5.1', available: true, can_update: false });
eq('a homebrew install links the release instead', [brew.kind, brew.href], ['brew', 'https://github.com/metravod/zori/releases/tag/v0.5.1']);
ok('homebrew hint names the upgrade', brew.title.includes('brew upgrade metravod/tap/zori'));
const running = { version: '0.5.0', phase: 'downloading', latest: 'v0.5.1', available: true, can_update: true };
eq('the running update shows its stage', versionView(running), { kind: 'busy', text: 'v0.5.0', to: '0.5.1', stage: 'downloading', title: 'Updating zori 0.5.0 → 0.5.1 — the console restarts when done' });
eq('installing stage', versionView({ ...running, phase: 'installing', target: 'v0.5.1' }).stage, 'installing');
eq('restarting stage', versionView({ ...running, phase: 'restarting', target: 'v0.5.1' }).to, '0.5.1');
// Right after the click, before the first probe: the job has begun, its stage is not in yet.
eq('the flag alone means updating', versionView({ version: '0.5.0', phase: 'idle', latest: 'v0.5.1' }, true).stage, 'updating');
eq('the flag wins over an available release', versionView({ ...running, phase: 'idle' }, true).kind, 'busy');

// ── what a restart costs ──────────────────────────────────
eq('idle console has nothing at stake', atStake({ snap: { nodes: { a: { status: 'done' }, b: { status: 'stopped' } } } }), { live: 0, drafts: 0 });
eq('live nodes and a planner chat count', atStake({ snap: { nodes: { a: { status: 'running' }, b: { status: 'waiting' }, c: { status: 'failed' } } }, chatSnap: { nodes: { chat: { status: 'running' } } } }), { live: 3, drafts: 0 });
store.set({ runId: null, flow: { name: 'f', tasks: [{ id: 'a' }, { id: 'b' }] }, drafts: {}, snap: null, chatSnap: null });
eq('a compose canvas counts as drafts', atStake(store.S).drafts, 2);
store.set({ runId: 'live', flow: { name: 'f', tasks: [] }, drafts: { c: {}, d: {} } });
eq('drafts in a run count', atStake(store.S).drafts, 2);

// ── through the server ────────────────────────────────────
const originalTimeout = globalThis.setTimeout, originalFetch = globalThis.fetch;
let reloads = 0, calls, plan, waits;
globalThis.setTimeout = () => 0;
globalThis.location = { reload() { reloads++; } };
const reset = () => { if (plan?.length) { failed++; console.error(`FAIL leftover plan: ${plan.length} steps never asked`); } reloads = 0; store.set({ version: { version: '0.5.0', phase: 'idle', latest: 'v0.5.1', available: true, can_update: true }, updating: false, toast: null }); };
const posted = async () => new Response('{}');
const answered = (body) => async () => ({ status: 200, ok: true, json: async () => body });
const down = async () => ({ status: 0 });
const draining = async () => ({ status: 503 });
globalThis.fetch = async (path, opts) => {
  calls.push([path, opts?.method || 'GET']);
  const step = plan.shift();
  if (!step) throw new Error('unexpected request ' + path);
  return step(path);
};
const fast = { wait: async () => { waits++; } };
let left;
// The port drops while the binary is swapped and the old server drains with
// 503s: neither is an answer, and the old version by name is not the new one.
reset(); calls = []; waits = 0; left = 0;
plan = [posted, answered({ version: '0.5.0', phase: 'downloading' }), answered({ version: '0.5.0', phase: 'installing' }), answered({ version: '0.5.0', phase: 'restarting', target: 'v0.5.1' }), draining, down, answered({ version: '0.5.1', phase: 'checking' })];
eq('update survives the gap and reloads', [await store.applyUpdate(fast), reloads, store.S.version.version, store.S.updating, calls[0], plan.length], [true, 1, '0.5.1', false, ['/api/update', 'POST'], left]);
eq('every probe asks the version endpoint', [...new Set(calls.slice(1).map((c) => c[0]))], ['/api/version']);
eq('only later probes wait for a tick', waits, 5);
// Once the port was seen down, the next answer is the new binary whatever it says.
reset(); plan = [posted, answered({ version: '0.5.0', phase: 'restarting' }), down, async () => ({ status: 404 })];
eq('a build that answers differently still brings the page back', [await store.applyUpdate(fast), reloads, plan.length], [true, 1, left]);
reset(); plan = [posted, draining, answered({ version: '0.5.1' })];
eq('a draining 503 counts as the gap too', [await store.applyUpdate(fast), reloads, plan.length], [true, 1, left]);
reset(); let seen;
plan = [posted, down, async () => { seen = store.S.version.phase; return { status: 200, ok: true, json: async () => ({ version: '0.5.1' }) }; }];
await store.applyUpdate(fast);
eq('while the port is down the chip reads restarting', [seen, reloads, plan.length], ['restarting', 1, left]);
// Without a gap only another version counts: the old one still draining goes on.
reset(); plan = [posted, answered({ version: '0.5.0', phase: 'downloading' }), answered({ version: '0.5.0', phase: 'restarting' }), answered({ version: '0.5.1' })];
eq('no gap needs the new version by name', [await store.applyUpdate(fast), reloads, plan.length], [true, 1, left]);
// The job gave up: an idle answer on the old version ends the wait with the error.
reset(); plan = [posted, answered({ version: '0.5.0', phase: 'idle', error: 'checksum mismatch for zori-v0.5.1.tar.gz' })];
eq('a failed job stops the wait', [await store.applyUpdate(fast), reloads, store.S.updating, plan.length], [false, 0, false, left]);
eq('the job error reaches the toast', store.S.toast, { text: 'checksum mismatch for zori-v0.5.1.tar.gz', kind: 'error', at: store.S.toast.at });
// A stalled probe in the job's stages is not an answer either: it times out.
reset(); plan = [posted, ...Array(4).fill(answered({ version: '0.5.0', phase: 'downloading' }))];
eq('a stalled job times out without a reload', [await store.applyUpdate({ ...fast, tries: 4 }), reloads, store.S.updating, plan.length], [false, 0, false, left]);
ok('the timeout says what to do', store.S.toast.text.includes('did not come back'));
// A refused POST (already running, Homebrew) is an error, not a wait.
reset(); calls = []; plan = [async () => new Response('an update is already running', { status: 409 })];
eq('a refused update does not probe', [await store.applyUpdate(fast), reloads, calls.length, store.S.toast.text, plan.length], [false, 0, 1, 'an update is already running', left]);
// A second click while the first waits is ignored.
reset(); let release, entered;
const pending = new Promise((r) => { entered = r; });
plan = [posted, () => new Promise((r) => { release = () => r({ status: 200, ok: true, json: async () => ({ version: '0.5.1' }) }); entered(); })];
const first = store.applyUpdate(fast);
await pending;
calls = [];
eq('a second click is ignored', [await store.applyUpdate(fast), calls.length], [false, 0]);
release(); eq('the first click finishes', await first, true);
eq('one update was posted', [reloads, plan.length], [1, left]);
// The server checks in the background: the page follows it until it lands.
// (The plain fetches here answer through `api`, as Responses.)
const responded = (body) => async () => new Response(JSON.stringify(body));
reset(); calls = [];
plan = [responded({ version: '0.5.1', phase: 'checking' }), responded({ version: '0.5.1', phase: 'checking' }), responded({ version: '0.5.1', phase: 'idle', latest: 'v0.5.1', available: false })];
eq('watch follows a background check', [await store.watchVersion(store.refreshVersion, async () => {}, 5), calls.length, plan.length], [{ version: '0.5.1', phase: 'idle', latest: 'v0.5.1', available: false }, 3, left]);
reset(); calls = [];
plan = [responded({ version: '0.5.1', phase: 'idle' })];
eq('watch stops at a settled answer', [await store.watchVersion(store.refreshVersion, async () => {}, 5), calls.length, plan.length], [{ version: '0.5.1', phase: 'idle' }, 1, left]);
reset(); calls = [];
plan = Array(3).fill(responded({ version: '0.5.1', phase: 'checking' }));
await store.watchVersion(store.refreshVersion, async () => {}, 2);
eq('watch gives up after its tries', [calls.length, plan.length], [3, left]);
globalThis.fetch = originalFetch; globalThis.setTimeout = originalTimeout; delete globalThis.location;

if (failed) { console.error(`version: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`version: ${passed} cases passed`);
