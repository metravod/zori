import { html, useEffect, useRef, useState } from './vendor/preact-htm.js';

export function applyHusky(task, husky) {
  const sameHarness = !task.harness || task.harness === husky.harness;
  return {
    ...task,
    husky: husky.name,
    harness: task.harness || husky.harness || '',
    model: task.model ?? (sameHarness ? husky.model : null) ?? null,
    cwd: task.cwd ?? husky.cwd,
    out: task.out ?? husky.out,
    view: task.view ?? husky.view,
    skills: [...new Set([...(husky.skills ?? []), ...(task.skills ?? [])])],
    env: { ...husky.env, ...task.env },
    args: task.args?.length ? task.args : husky.args ?? [],
  };
}

export function effectiveHuskies(personal, builtins) {
  const byName = new Map(builtins.map((husky) => [husky.name, husky]));
  for (const husky of personal) {
    byName.set(husky.name, { ...husky, overridesBuiltin: byName.has(husky.name) });
  }
  return [...byName.values()];
}

export function validateHuskyDraft(husky, harnesses, otherNames = []) {
  const { name, description, harness, model, cwd, view, skills, out, args, env } = husky;
  if (typeof name !== 'string' || !/^[a-z0-9][a-z0-9-]{0,39}$/.test(name)) return 'Name must use 1–40 lowercase letters, digits or hyphens and start with a letter or digit';
  if (otherNames.includes(name)) return `Duplicate husky '${name}'`;
  if (description != null && (typeof description !== 'string' || /[\r\n]/.test(description))) return 'Description must be one line';
  if (cwd != null && (typeof cwd !== 'string' || !/^(\/|~\/|[a-z]:[\\/]|\\\\)/i.test(cwd))) return 'Working directory must be absolute or start with ~/';
  if (view != null && !['compare', 'derby'].includes(view)) return 'View must be compare, derby or empty';
  if (out != null && typeof out !== 'string') return 'Expected output must be text';
  if (harness != null) {
    const connector = harnesses.find((item) => item.id === harness);
    if (!connector?.is_agent) return `Harness '${harness}' must be a known agent`;
    if (model != null && (typeof model !== 'string' || !model.trim())) return 'Model must have an id';
    if (model != null && !connector.supports_model) return `Harness '${harness}' cannot take a per-run model`;
  } else if (model != null) return 'A model requires a harness';
  if (skills !== undefined && (!Array.isArray(skills) || skills.some((skill) => typeof skill !== 'string'))) return 'Skills must be a list of names';
  if (args !== undefined && (!Array.isArray(args) || args.some((arg) => typeof arg !== 'string'))) return 'Arguments must be a JSON array of strings';
  if (env !== undefined && (env === null || typeof env !== 'object' || Array.isArray(env) || Object.values(env).some((value) => typeof value !== 'string'))) return 'Environment must be a JSON object with string values';
  return null;
}

function lastPairKey(name) {
  return `zori.husky.lastPair.${name}`;
}
function pairKey(pair) {
  return JSON.stringify([pair.harness, pair.model]);
}

export function HarnessSheet({ husky, fleet, onUse, onCancel, onOpenModels }) {
  const dialog = useRef();
  const [choice, choose] = useState(() => {
    try { return localStorage.getItem(lastPairKey(husky.name)); }
    catch { return null; }
  });
  const pair = fleet.find((item) => pairKey(item) === choice) ?? fleet[0];
  useEffect(() => {
    const el = dialog.current;
    el.showModal();
    return () => el.close();
  }, []);
  const usePair = (event) => {
    event.preventDefault();
    if (!pair) return;
    try { localStorage.setItem(lastPairKey(husky.name), pairKey(pair)); }
    catch { /* storage can be unavailable in private browsing */ }
    onUse(pair);
  };
  return html`<dialog class="harness-sheet" ref=${dialog} aria-labelledby="harness-sheet-title"
    onCancel=${(e) => { e.preventDefault(); onCancel(); }}
    onClick=${(e) => { if (e.target === dialog.current) onCancel(); }}
    onKeyDown=${(e) => e.stopPropagation()}>
    <form onSubmit=${usePair}>
      <h2 id="harness-sheet-title">Put a harness on <strong>${husky.name}</strong></h2>
      ${husky.description && html`<p>${husky.description}</p>`}
      ${fleet.length ? html`<div class="harness-pairs">
        ${fleet.map((item) => html`<label class="harness-pair" key=${pairKey(item)}>
          <input type="radio" name="harness-pair" checked=${item === pair} onChange=${() => choose(pairKey(item))} />
          <span class=${'hz hz-' + item.harness}>${item.harness}</span><span>${item.model}</span>
        </label>`)}
      </div>` : html`<p>Your fleet is empty</p>`}
      <div class="harness-actions">
        <button type="button" class="btn" onClick=${onCancel}>Cancel</button>
        ${pair ? html`<button class="btn pri" type="submit">Use</button>`
          : html`<button class="btn pri" type="button" onClick=${onOpenModels}>Open Harness</button>`}
      </div>
    </form>
  </dialog>`;
}
