import assert from 'node:assert/strict';
import { applyHusky, effectiveHuskies, validateHuskyDraft } from './husky.js';

const reviewer = {
  name: 'reviewer', harness: 'codex', model: 'gpt', cwd: '~/work',
  skills: ['review', 'plain'], out: 'List findings', view: 'compare',
  args: ['--flag'], env: { A: 'preset', B: 'preset' },
};
const resolved = applyHusky({ id: 'review', in: 'Read changes' }, reviewer);
assert.equal(resolved.harness, 'codex');
assert.equal(resolved.model, 'gpt');
assert.equal(resolved.cwd, '~/work');
assert.equal(resolved.husky, 'reviewer');
assert.equal(resolved.in, 'Read changes');
assert.equal(resolved.view, 'compare');

const edited = applyHusky({
  harness: 'claude', skills: ['plain', 'edited'], out: '', cwd: '/project',
  args: ['--own'], env: { B: 'own' },
}, reviewer);
assert.equal(edited.harness, 'claude');
assert.equal(edited.model, null);
assert.equal(edited.out, '');
assert.equal(edited.cwd, '/project');
assert.deepEqual(edited.skills, ['review', 'plain', 'edited']);
assert.deepEqual(edited.args, ['--own']);
assert.deepEqual(edited.env, { A: 'preset', B: 'own' });
assert.deepEqual(applyHusky(edited, reviewer), edited);
assert.equal(applyHusky({ harness: 'codex' }, reviewer).model, 'gpt');
assert.equal(applyHusky({ harness: 'claude', model: 'opus' }, reviewer).model, 'opus');

const compare = { name: 'compare', builtin: true, view: 'compare', skills: ['zori-compare'] };
const personal = { name: 'compare', harness: 'claude' };
assert.deepEqual(effectiveHuskies([], [compare]), [compare]);
assert.deepEqual(effectiveHuskies([personal], [compare]), [{ ...personal, overridesBuiltin: true }]);
assert.equal(applyHusky({ harness: 'codex', model: 'gpt' }, compare).model, 'gpt');

const harnesses = [
  { id: 'codex', is_agent: true, supports_model: true },
  { id: 'flagless', is_agent: true, supports_model: false },
  { id: 'echo', is_agent: false, supports_model: false },
];
assert.equal(validateHuskyDraft(reviewer, harnesses), null);
assert.equal(validateHuskyDraft(compare, harnesses), null);
assert.match(validateHuskyDraft(reviewer, harnesses, ['reviewer']), /Duplicate/);
for (const [patch, expected] of [
  [{ name: 'Bad' }, /Name/],
  [{ description: 'two\nlines' }, /Description/],
  [{ cwd: './relative' }, /Working directory/],
  [{ view: 'unknown' }, /View/],
  [{ harness: null }, /requires a harness/],
  [{ harness: 'echo' }, /known agent/],
  [{ harness: 'flagless' }, /per-run model/],
  [{ args: 'bad' }, /Arguments/],
  [{ env: { A: 7 } }, /Environment/],
]) assert.match(validateHuskyDraft({ ...reviewer, ...patch }, harnesses), expected);

console.log('husky: expansion, override and draft validation passed');
