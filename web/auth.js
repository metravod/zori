// Sign-in gate rendered when console authentication is active and the browser
// does not hold a valid session cookie.
import { html, useEffect, useRef, useState } from './vendor/preact-htm.js';
import { Icon } from './icons.js';
import { login } from './store.js';

export function authGateState(auth) {
  if (!auth || !auth.checked) return 'checking';
  if (auth.enabled && !auth.authenticated) return 'login';
  return 'ready';
}

export function Login({ s }) {
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const inputRef = useRef(null);
  const hasPassword = s.auth?.has_password !== false;
  const host = typeof location === 'undefined' ? 'localhost' : location.host || 'localhost';

  useEffect(() => {
    if (hasPassword) inputRef.current?.focus();
  }, [hasPassword]);

  const submit = async (e) => {
    e.preventDefault();
    if (!hasPassword || busy || !password) return;
    setBusy(true);
    setError('');
    try {
      await login(password);
      setPassword('');
    } catch (err) {
      setError(err?.message || 'Sign-in failed');
      inputRef.current?.focus();
      inputRef.current?.select?.();
    } finally {
      setBusy(false);
    }
  };

  return html`<div class="auth-screen">
    <form class="auth-card" autocomplete="on" onSubmit=${submit}>
      <div class="auth-head">
        <div class="z-brand-lockup"><span class="z-emblem" aria-hidden="true" /><strong class="z-word">zori</strong></div>
        <span class="auth-host"><${Icon} n="lock" s=${12} /> ${host}</span>
      </div>
      ${s.auth?.reason && html`<div class="auth-note">${s.auth.reason}</div>`}
      ${hasPassword
        ? html`
          <p class="auth-copy">Enter your console password to unlock runs and agents.</p>
          <input class="sr-only" type="text" name="username" autocomplete="username" value="zori" readOnly tabIndex=${-1} aria-hidden="true" />
          <label class="auth-field">
            <span>Password</span>
            <input
              ref=${inputRef}
              class="inp"
              type="password"
              name="password"
              autocomplete="current-password"
              placeholder="Console password"
              disabled=${busy}
              value=${password}
              onInput=${(e) => { setPassword(e.target.value); if (error) setError(''); }}
            />
          </label>
          ${error && html`<div class="auth-err" role="alert">${error}</div>`}
          <button class="btn pri auth-submit" type="submit" disabled=${busy || !password}>
            <${Icon} n="lock" s=${12} /> ${busy ? 'Signing in…' : 'Sign in'}
          </button>
        `
        : html`
          <p class="auth-copy">Password sign-in is not configured on this server (Bearer-token mode only).</p>
          <p class="auth-copy dim">Run <code>zori auth set-password</code> and restart <code>zori ui</code> to enable browser login.</p>
        `}
    </form>
  </div>`;
}
