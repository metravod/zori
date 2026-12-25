# ADR: Derby P2 — арма как пайплайн (intra-run сабграф)

- Статус: **принято к реализации** (2026-12-24, `@architect`, crew `zori-dev-team`); продолжение [derby-science.md](derby-science.md) (P1), источник — [design note art-221](art-221) §Часть 2(i)
- Опирается на: `depends_on` судьи = sink-ноды армов; `result.patch` sink-ноды уже кумулятивен против pinned base; `delta.patch` — по-недовые правки; `spawned_by` — provenance, не граница

## 0. Коротко

Arm в derby сегодня — одна нода. P2 позволяет арме быть **именованным сабграфом**: несколько нод пайплайна, разделяющих метку `arm:`, сходятся в sink-ноду, от которой зависит судья. Досье собирает per-node evidence внутри армы, судья получает pipeline rubric. Граница армы — **явная метка + конус предков**, без нового синтаксиса зависимостей и без изменения планировщика.

## 1. Решения

### 1.1 Граница армы: `arm:` метка на задачах + конус предков sink'а

```yaml
- id: impl
  arm: pipeline-a
  ...
- id: test
  arm: pipeline-a
  depends_on: [impl]
  ...
- id: review
  arm: pipeline-a
  depends_on: [test]
  ...
- id: judge
  husky: derby
  depends_on: [review, other-sink]
```

- `Task.arm: Option<String>` — свободная метка (1–100 chars), валидируется как `condition`.
- Судья по-прежнему ждёт **sink-ноды** через `depends_on` — scheduling не меняется.
- При сборке досье для каждой dep: если у её задачи есть `arm`, члены армы = dep + транзитивные предки по `depends_on`, у которых `task.arm` совпадает. Без метки — арма = одна нода (полная обратная совместимость).
- Метка обязана быть уникальной внутри run: два пайплайна с одинаковым `arm` не пересекаются по конусу, но если конусы пересекутся — config validation warning, досье берёт только конус sink'а.
- **Отвергнуто:**
  - *Неявный конус без метки* — при общих upstream-нодах граница армы недетерминирована; для «науки» нужна декларация.
  - *Spawn-tree по `spawned_by`* — работает только для runtime-spawned подграфов; статические пайплайны в YAML не покрывает, а `spawned_by` — серверный provenance, не дизайн-граница.
  - *`group:`/`arm:` на уровне depends_on судьи* — `depends_on` участвует в топологической сортировке, псевдо-id сломают планировщик.

### 1.2 Evidence granularity и бюджет досье

На каждую ноду армы (кроме sink'а, которая уже представлена как раньше):

- **Всегда:** топологический порядковый alias внутри армы (`A.1`, `A.2`, … — по `depends_on`-order, не по node id: id может выдать harness), status, metrics (secs/attempts/nudges/retries/asks/tokens/cost), `delta.patch` diffstat + hunk catalog, truncated output (~1500 chars, через `blind_text`).
- **Полный `delta.patch`:** только если суммарный размер патчей армы ≤ 32 KB; иначе только hunk catalog + явный маркер `patch: truncated`. Sink-нода сохраняет полный `result.patch` как сейчас.
- **Бюджет:** per-arm prompt evidence ≤ ~48 KB; сверх — outputs усекаются до 500 chars, hunk catalog ограничивается первыми 200 строками с маркером. Константы в `derby.rs`, документируются.
- Check остаётся на sink-worktree (содержит весь пайплайн) — per-node checks не вводим.
- `ReportArm` получает `nodes: Vec<ArmNode>` (skip_serializing_if empty — старые досье/отчёты не меняются).

```rust
struct ArmNode {
    alias: String,        // "A.1"
    status: TaskStatus,
    metrics: TaskMetrics,
    diff: DiffStat,
    output: String,       // blinded, truncated
    patch: Option<String>,// bounded delta.patch
}
```

### 1.3 Pipeline rubric

Когда арма развернулась в >1 ноды, дефолтная рубрика заменяется на pipeline-вариант (переопределяется `in:` как раньше, ключи иные — `effective_rubric` получает флаг `pipeline`):

| key | name | scale 0–2 |
|---|---|---|
| `pipeline-solved` | Pipeline completed | 0=не все стадии Done / check не зелёный; 1=частично; 2=все стадии Done, check зелёный |
| `stage-quality` | Intermediate stage quality | качество промежуточных outputs/патчей по hunk-каталогу |
| `error-recovery` | Failure/ASK handling | корректная обработка failed/Skipped/ASK внутри пайплайна |
| `resource-use` | Resource efficiency | агрегированные secs/cost/tokens относительно других армов |

Якоря те же (hunk/quote/metric); metric allowlist дополняется `arm.nodes`, `arm.check.flaky` (из P1) при необходимости — минимум: существующие ключи достаточны, добавлять только если попросят.

### 1.4 UI — компактно, в объёме P2

`web/derby.js`: у армы с `nodes.len() > 1` — бейдж «N nodes» и раскрываемый список стадий (alias, status, secs, cost). Без графового canvas — дерево уже есть в run view, дублировать не надо. Полноценный pipeline-graph в Derby dashboard — отдельная задача.

### 1.5 Документация

Отдельный ADR (этот файл) — P1 ADR описывает node-level «науку»; arm-expansion — другой механизм. `docs/compare-and-derby.md` и `skills/zori-derby.md` обновляются под pipeline-рубрику и `nodes[]` evidence.

## 2. Риски

- **Досье ballooning** — закрыто бюджетами §1.2; худший случай ограничен константами.
- **Утечка через node alias** — alias топологический, не id; outputs проходят `blind_text`.
- **Пересечение конусов** — взяты только предки sink'а с совпадающей меткой; общие upstream без метки в арму не входят.
- **Старые frozen dossier** — `nodes`/`arm` поля serde-default; `frozen_dossier_current` должен учитывать arm-метки (новое поле evidence fingerprint: добавить `arm` задачи в fingerprint dep'ов? — да: fingerprint уже хеширует patch+output+attempts; arm-метка меняет только структуру досье, не evidence — но rubric pipeline/default меняется от числа нод → расширить `frozen_dossier_current` сравнением `arm.nodes.len()` производного? Проще: включить в fingerprint dep'а его `arm` label и число arm-членов).
