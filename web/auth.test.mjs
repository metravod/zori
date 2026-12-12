// Run: node web/auth.test.mjs
// Tests for the console auth gate, login/logout lifecycle, and 401 session expiry.
import { authGateState } from './auth.js';
import { S, set, api, boot, checkAuth, login, logout } from './store.js';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const eq = (name, a, b) => ok(name, JSON.stringify(a) === JSON.stringify(b), `\n  got  ${JSON.stringify(a)}\n  want ${JSON.stringify(b)}`);

eq('unchecked auth stays on splash gate', authGateState({ checked: false, enabled: false, authenticated: true }), 'checking');
eq('enabled + unauthenticated shows login gate', authGateState({ checked: true, enabled: true, authenticated: false }), 'login');
eq('enabled + authenticated enters console', authGateState({ checked: true, enabled: true, authenticated: true }), 'ready');
eq('disabled auth enters console directly', authGateState({ checked: true, enabled: false, authenticated: true }), 'ready');

const originalFetch = globalThis.fetch;
const originalSetInterval = globalThis.setInterval;
const originalClearInterval = globalThis.clearInterval;
const originalSetTimeout = globalThis.setTimeout;
globalThis.setInterval = () => 99;
globalThis.clearInterval = () => {};
globalThis.setTimeout = () => 0;

try {
  // 1. boot() checks /api/auth/status first and stops without calling protected endpoints when locked.
  const calls = [];
  globalThis.fetch = async (path) => {
    calls.push(path);
    if (path === '/api/auth/status') {
      return new Response(JSON.stringify({ enabled: true, authenticated: false, has_password: true }));
    }
    return new Response(JSON.stringify({ error: 'authentication required' }), { status: 401 });
  };
  set({ auth: { checked: false, enabled: false, authenticated: true, has_password: true, reason: null }, runs: [] });
  await boot();
  eq('locked boot calls only /api/auth/status', calls, ['/api/auth/status']);
  eq('locked boot transitions gate to login', authGateState(S.auth), 'login');

  // 2. Failed login surfaces the server JSON error message without unlocking.
  globalThis.fetch = async (path) => {
    if (path === '/api/auth/login') {
      return new Response(JSON.stringify({ error: 'invalid password' }), { status: 401 });
    }
    return new Response('{}');
  };
  let loginErr = null;
  try { await login('wrong'); } catch (e) { loginErr = e.message; }
  eq('failed login surfaces server error', loginErr, 'invalid password');
  eq('failed login keeps gate locked', authGateState(S.auth), 'login');

  // 3. Successful login unlocks and boots console state.
  const postLoginCalls = [];
  globalThis.fetch = async (path) => {
    postLoginCalls.push(path);
    if (path === '/api/auth/login') return new Response(JSON.stringify({ ok: true }));
    if (path === '/api/harnesses') return new Response(JSON.stringify([{ id: 'echo' }]));
    if (path === '/api/fleet') return new Response(JSON.stringify({ models: [], huskies: [], builtin_huskies: [] }));
    if (path === '/api/settings') return new Response(JSON.stringify({ default_cwd: '/tmp/proj' }));
    if (path === '/api/runs') return new Response(JSON.stringify([{ run_id: 'r1', flow_name: 'demo', status: 'completed' }]));
    if (path === '/api/flows') return new Response(JSON.stringify([]));
    if (path === '/api/version') return new Response(JSON.stringify({ version: '0.6.0', phase: 'idle' }));
    return new Response('{}');
  };
  await login('correct-horse-99');
  eq('successful login opens console gate', authGateState(S.auth), 'ready');
  ok('successful login loads harnesses and runs', postLoginCalls.includes('/api/harnesses') && postLoginCalls.includes('/api/runs'));
  eq('runs loaded after login', S.runs.length, 1);

  // 4. Mid-session 401 drops back to the login screen with a clear reason.
  globalThis.fetch = async () => new Response(JSON.stringify({ error: 'authentication required' }), { status: 401 });
  let expiredErr = null;
  try { await api('/api/runs'); } catch (e) { expiredErr = e.message; }
  eq('401 error message parsed from JSON', expiredErr, 'authentication required');
  eq('401 returns gate to login', authGateState(S.auth), 'login');
  ok('401 sets expiry reason', /expired/i.test(S.auth.reason || ''));

  // 5. Logout clears loaded runs/settings and locks the gate.
  set({
    runs: [{ run_id: 'r1' }],
    settings: { default_cwd: '/tmp/proj' },
    auth: { checked: true, enabled: true, authenticated: true, has_password: true, reason: null },
  });
  globalThis.fetch = async () => new Response(JSON.stringify({ error: 'revocation store unavailable' }), { status: 500 });
  const failedLogout = await logout();
  eq('failed logout reports failure to caller', failedLogout, false);
  eq('failed logout keeps client honestly authenticated', S.auth.authenticated, true);

  let sawLogout = false;
  globalThis.fetch = async (path, opts) => {
    if (path === '/api/auth/logout' && opts?.method === 'POST') sawLogout = true;
    return new Response(JSON.stringify({ ok: true }));
  };
  await logout();
  ok('logout POSTs /api/auth/logout', sawLogout);
  eq('logout clears runs from client memory', S.runs, []);
  eq('logout clears settings from client memory', S.settings, null);
  eq('logout locks the UI gate', authGateState(S.auth), 'login');

  // 6. checkAuth() marks disabled servers as ready immediately.
  globalThis.fetch = async () => new Response(JSON.stringify({ enabled: false, authenticated: true, has_password: false }));
  const disabled = await checkAuth();
  eq('disabled server reports ready', authGateState(disabled), 'ready');
} finally {
  globalThis.fetch = originalFetch;
  globalThis.setInterval = originalSetInterval;
  globalThis.clearInterval = originalClearInterval;
  globalThis.setTimeout = originalSetTimeout;
}

if (failed) process.exit(1);
console.log(`auth.test: ${passed} passed`);
