# ADR: Run Derby — слепое сравнение целых прогонов (inter-run)

- Статус: **принято к реализации** (2026-12-25, `@architect`, crew `zori-dev-team`); P3 из [design note art-221](art-221) §Часть 2(ii), после [derby-science.md](derby-science.md) (P1) и [derby-pipeline.md](derby-pipeline.md) (P2)
- Опирается на: `Manifest`/`manifest.json` (индекс run'а), `result.patch`/`delta.patch`/`check.json` per-node артефакты, `ArmNode`/`ReportArm.nodes` из P2, blinding-семантика P1

## 0. Коротко

Run derby сравнивает **целые прогоны одного flow** с разными конфигами (fleet/harness mix/skills). Это не flow-узел: run'ы не являются зависимостями графа. Форма — **отдельная команда `zori derby --runs …`**, которая создаёт обычный pipeline-run с единственной judge-нодой; её «армы» — внешние run id. Досье, blind, repair-gate, verdict-контракт и dashboard переиспользуются из node-derby через обобщение `ReportArm`.

## 1. Форма: команда, не узел

```bash
zori derby --runs run-a,run-b,run-c \
  --harness codex --model gpt-6.2-sol \
  [--check "python3 -m unittest -v"] [--in "rubric overrides"] \
  [--name my-experiment]
```

- Создаёт run с одним узлом `judge` (`view: derby`), harness/model обязательны (флагами или fleet default).
- `--runs` — 2..8 run id из runs root; все должны существовать и быть `kind: pipeline` (chat/crew отклоняются с явной ошибкой). Разные `flow_name` — warning в досье, не отказ (эксперименты «flow A vs flow B» легитимны, но редки).
- `RunKind` не расширяем: судейский run — обычный Pipeline, отличие только в происхождении армов. В `manifest.json` судейского run'а `flow_name` = `run-derby:<name>` для provenance.
- Почему не узел внутри run'а A: зависимость от чужого run нарушила бы модель графа (runs независимы, GC их удаляет по отдельности, blinding seed привязан к run_id судьи). Почему не «внешний judge без run'а»: потеряли бы session resume, repair-gate, transcript и dashboard — всё это уже есть в run-машинерии.

## 2. Evidence: run → обобщённый ReportArm

`ReportArm` из P2 уже имеет `nodes: Vec<ArmNode>`. Для run-армы:

- `arm.id` = run_id сравниваемого прогона; `arm.run = Some(run_id)` (новое поле, serde-default).
- `arm.nodes` = узлы того run'а, каждый как `ArmNode`: топо-alias `R.1..R.n` (по `manifest.levels`), status, metrics (из `TaskNode.metrics`), `delta.patch` diffstat + hunk catalog, output усечённый ~800 chars через `blind_text`.
- `arm.output` = синтезированная сводка: финальные outputs терминальных нод (нет dependents), каждый с префиксом alias, суммарно ≤ 4 KB.
- `arm.diff` = diffstat по **терминальным** `result.patch` (у каждой терминальной ноды cumulative patch vs base); `arm.patches` — полные патчи терминальных нод, каждый ≤ 32 KB, иначе stat-only + маркер.
- `arm.metrics` = агрегат run'а: сумма secs/cost/tokens по нодам, attempts sum, failed/skipped counts.
- `arm.check` = опциональный `--check`, прогоняемый в worktree **терминальной** ноды, если она ещё жива; иначе `not_run("worktree-gone")` — честная деградация, GC (D18) не блокирует судью.
- `arm.condition` не используется; вместо этого `condition` = `flow_name` + harness-mix summary? Нет — condition остаётся свободной меткой; для run-derby оператор может передать `--label name=cond1,name=cond2` для группировкиrun'ов в conditions (переиспользуем P1 ConditionGroup).

**Бюджет досье:** per-run arm ≤ ~64 KB prompt evidence (nodes outputs 800 chars, патчи bounded); всего ≤ 8 армов → ≤ ~512 KB, что для judge-контекста приемлемо с существующими truncate-константами. При превышении — outputs до 300 chars, hunk catalog до 100 строк, маркеры `truncated`.

Сборка — новая функция `gather_run_arms(runs_root, run_ids, …)` рядом с `gather_arms`; manifest читается через существующий `ManifestStore`/serde, никакой новой persistence.

## 3. Blinding

- Те же буквы A..H; seed = `sha256("run-derby" ∥ judge_run_id ∥ sorted(run_ids))` — Judge run_id уникален → разметка стабильна между repair-раундами (DerbyMark хранит blinding, как сейчас) и отлична от любого node-derby.
- Run id'ы сравниваемых прогонов — такие же идентификаторы, как node id: `blind_text`/`aliases` маскируют их в `<run-N>` наряду с путями и harness-именами из манифестов.

## 4. Verdict storage и API

- Вердикт живёт в судейском run'е: `tasks/judge/derby.json` (существующий кэш) + zori-derby блок в транскрипте; repair-gate и `DerbyMark` работают без изменений.
- `GET /api/runs/:id/derby/:node` отдаёт тот же `Report`; для run-арм `ReportArm.run` заполнен, `id` = run_id — UI может ссылаться на сравниваемый run.
- Обратных аннотаций на сравниваемые run'ы **нет** в v1 (не мутируем чужие runs); связь однонаправленная: judge run → compared runs.

## 5. UI — минимальный объём в P3

- Dashboard `web/derby.js` уже рендерит arms/scores/verdicts — для run-арм добавляем: иконка/бейдж «run», ссылку на run, агрегатные метрики (total secs/cost/failed) вместо per-node панели.
- Nodes-дерево армы — переиспользовать раскрываемый список из P2 (alias, status, secs).
- Runs list: кнопка/действие «Derby…» с multi-select run'ов → открывает CLI-команду в диалоге (v1 может быть только CLI + кнопка копирования команды; полноценный picker — позже).

## 6. Run-level rubric (default, override через --in)

| key | name | scale 0–2 |
|---|---|---|
| `run-completed` | Run completed cleanly | 0=критические ноды failed/skipped; 1=частично; 2=все обязательные ноды Done |
| `artifact-correctness` | Final artifacts correct | терминальные патчи решают задачу, check зелёный |
| `efficiency` | Resource efficiency | агрегированные secs/cost/tokens vs другие run'ы |
| `robustness` | Failure handling | failed/ASK/retry обработаны корректно, нет silent corruption |

Те же якоря; metric allowlist дополняется `arm.nodes`, `arm.metrics.*` — существующие ключи (`secs`, `cost_usd`, `check.exit_code`, `diff.*`) работают на агрегатах без изменений.

## 7. Уточнения по итогам QA (art-298)

- **K1 — fleet default реализуем, не правим ADR.** `--harness`/`--model` становятся опциональными: judge-задача синтезируется с `husky: derby` + явным `view: derby`, и fleet-husky `derby` (named preset) может подставить harness/model через обычную husky-экспансию. Если пара не разрешилась — понятная ошибка на plan time. Заодно это лечит QA #8: personal husky `derby` больше не может снять `view: derby`, т.к. view задан явно в JSON, а не только пресетом.
- **K2 — warning о разных flow_name дублируется в brief.** Помимо `eprintln`, при `flow_names.len() > 1` в `in:` судьи добавляется строка вида `Note: compared runs come from different flows: <names>. Score every arm against the same brief.` — она попадает в досье/промпт, judge видит не-like-for-like контекст.

## 8. Риски

- **Размер досье** — бюджеты §2 + cap 8 run'ов; сверх — отказ с явной ошибкой, не молчаливое усечение.
- **GC/worktree gone** — check и полные патчи деградируют в stat-only/not_run; досье честно маркирует.
- **Сравнение разных flow** — warning, не отказ; rubric судит «результат vs бриф», бриф в `--in` обязателен к уточнению оператором.
- **Prompt-инъекции из чужих run'ов** — outputs сравниваемых run'ов проходят `blind_text`; `<run-N>` алиасы вместо id.
