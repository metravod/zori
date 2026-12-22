// Run: node web/dialogue-css.test.mjs
// Structural regression checks for the hybrid ops-console/chat-native dialogue
// design. These assertions intentionally inspect class hooks and media-query
// capability gates that browser behavior depends on but pure JS tests cannot see.
import { readFileSync } from 'node:fs';

let failed = 0, passed = 0;
const ok = (name, cond, detail = '') => { if (cond) passed++; else { failed++; console.error(`FAIL ${name} ${detail}`); } };
const css = readFileSync(new URL('./styles.css', import.meta.url), 'utf8');
const panels = readFileSync(new URL('./panels.js', import.meta.url), 'utf8');
const transcript = readFileSync(new URL('./node-transcript.js', import.meta.url), 'utf8');
const phone = readFileSync(new URL('./phone.js', import.meta.url), 'utf8');

ok('planner bubble classes are retired from markup', !/planner-turn\s+|\bbub\s*(?:me|ai)?['"`]/.test(panels));
ok('planner bubble styling is retired from CSS', !/(^|\s)\.bub(?:\.me|\.ai)?\s*[{,]/.test(css));
ok('planner reuses the unified TurnBlock primitive', panels.includes('<${TurnBlock} row=${plannerTurnRow(turn, model)}'));
ok('planner uses follow-tail instead of unconditional scroll snapping', panels.includes('useFollowTail(ref, [s.chat') && !panels.includes('if (ref.current) ref.current.scrollTop = ref.current.scrollHeight'));
ok('planner live band surfaces real tool activity', panels.includes('node?.progress?.activity || progress'));
ok('proposal hash-sync state is modeled', panels.includes('proposalDetailSyncing') && panels.includes('Syncing spec…'));
ok('turn overflow actions are implemented as a bottom sheet', transcript.includes('TurnActionSheet') && transcript.includes('turn-more'));
ok('turn inline actions are gated to fine-pointer hover contexts', css.includes('@media (hover: hover) and (pointer: fine)') && css.includes('.turn:hover .turn-actions'));
ok('touch turn overflow is capability-gated rather than width-gated', css.includes('@media (hover: none), (pointer: coarse)') && /\.turn \.turn-more \{ display: inline-grid; width: 44px; height: 44px; \}/.test(css));
ok('phone human turns are right-aligned elevated anchors', css.includes('.phone .np-log .turn.role-human') && /max-width:\s*88%/.test(css) && css.includes('border-radius: 16px 16px 4px 16px'));
ok('desktop human turns remain flat left-rail rows', /\.turn\.role-human \{ background: rgba\(68,147,248,\.055\); border-left-color: var\(--blue\); \}/.test(css));
ok('permanent phone np-acts action strip is gone', !css.includes('.np-acts') && !panels.includes('np-acts'));
ok('phone node overflow actions are in a sheet', panels.includes('NodeActionsSheet') && panels.includes('aria-label="Node actions"'));
ok('live phone stop control remains inline while running', panels.includes('np-stop-inline'));
ok('phone failure card keeps transcript-local recovery actions', panels.includes('PhoneFailureActions') && panels.includes('includeCurrent=${false}'));
ok('ASK height cap applies only to pinned NodePanel cards while inline cards expand cleanly', css.includes('.ask-pin { max-height: 34%; overflow-y: auto;') && css.includes('.ask-inline { max-height: none; overflow: visible; }') && /\.phone \.ask-pin \{[^}]*max-height: 32dvh;/.test(css) && css.includes('.ask-chip') && /white-space:\s*normal/.test(css) && css.includes('align-items: center; padding: 8px 10px'));
ok('ASK reply uses full-width capsule composer with bottom-aligned amber send button', css.includes('.ask-reply {') && css.includes('.ask-reply .ask-send {') && css.includes('.phone .np-compose.ask-reply') && css.includes('align-items: flex-end'));
ok('phone composer is a capsule with a circular send target', /border-radius:\s*22px/.test(css) && /\.phone \.send-round[\s\S]*border-radius:\s*50%/.test(css));
ok('keyboard mode collapses bottom tabs and uses visual viewport height', css.includes('.phone.kb-open .phone-tabs') && css.includes('height: var(--vv-h, 100dvh)') && phone.includes('visualViewport'));
ok('markdown tables are contained for narrow screens', css.includes('.md-table-wrap') && css.includes('overflow-x: auto'));
ok('lazy detail hydration uses a status skeleton', transcript.includes('TranscriptSkeleton') && css.includes('.lazy-skel'));
ok('lazy detail failure is a visible retryable state', transcript.includes('DetailLoadError') && panels.includes('retryNodeDetail') && css.includes('.lazy-error'));
ok('sheet focus restoration uses explicit trigger refs', transcript.includes('useSheetFocus(first, onClose, returnFocus') && transcript.includes('returnFocus=${more}') && panels.includes('returnFocus=${moreRef}') && panels.includes('returnFocus=${pickerRef}'));
ok('turn sheet scrim dismissal stops propagation', transcript.includes('turn-sheet-scrim" onClick=${(e) => { e.stopPropagation(); onClose(); }}'));
ok('pure-proposal planner turns can omit the empty body fallback', panels.includes('omitEmpty:') && transcript.includes('empty && row.omitEmpty'));
ok('keyboard-open settled nodes do not reserve an empty metrics strip', css.includes('.phone.kb-open .np-phone .np-m { min-height: 0; padding-block: 0; }'));
ok('pinch-zoomed visual viewports do not count as keyboard compression', phone.includes('pinchScale <= 1.05') && phone.includes('vv.scale'));
ok('reduced motion is explicitly honored', css.includes('@media (prefers-reduced-motion: reduce)'));
ok('tap targets remain 44px on phone', css.includes('.phone .btn, .phone .ib') && css.includes('min-height: 44px'));
ok('planner-fleet sliders icon is removed from composer and styles', !panels.includes('planner-fleet') && !phone.includes('onEditFleet') && !css.includes('.planner-fleet'));
ok('desktop planner uses custom dark listbox dropdown while phone keeps native select', panels.includes('function PlannerModelSelect') && panels.includes('aria-haspopup="listbox"') && panels.includes('role="listbox"') && panels.includes('<select id="planner-model"') && css.includes('.desktop .planner-desktop .z-model-menu'));
ok('desktop app sets dark color-scheme and unified mobile-style chat language', /\.app\.desktop\s*\{[\s\S]*color-scheme:\s*dark;/.test(css) && css.includes('.desktop .d-inspector .np-log .turn.role-human') && css.includes('.desktop .d-inspector .np-log .role-planner .model-tag { display: none; }') && css.includes('.desktop .d-inspector .np-log .turn-body,'));
ok('PlannerProposal renders inline harness/model picker for desktop and phone', panels.includes('function ProposalAgentPicker') && panels.includes('prop-agent-btn') && css.includes('.prop-agent-pop') && css.includes('.prop-agent-sheet'));

if (failed) { console.error(`dialogue-css: ${failed} failed, ${passed} passed`); process.exit(1); }
console.log(`dialogue-css: ${passed} cases passed`);
