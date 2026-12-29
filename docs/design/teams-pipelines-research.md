# ADR (черновик): Teams / Pipelines / Research — развести Runs и сделать повторяемые эксперименты с Derby

- Статус: **proposed; P0 принят к реализации оператором 2026-12-29** (2026-12-29, `@architect`, crew `zori-dev-team`). Оператор обозначил направление; детали Research
  придут, когда начнутся реальные эксперименты. Здесь фиксируется модель и безопасный первый шаг. Остальное намеренно оставлено открытым.
- Опирается на: `RunKind {Pipeline, Chat, Crew}` (`src/state.rs`), `zori-flows/` + `/api/flows` (`src/ui/catalog.rs`),
  crew-создание (`src/ui/crew.rs`), Derby P1–P3 ([derby-science](derby-science.md), [derby-pipeline](derby-pipeline.md),
  [run-derby](run-derby.md)): `condition`, `check_repeats`, `arm:`, `zori derby --runs --label --name`.

## 0. Коротко

Сейчас разные вещи свалены в один список. **Runs** показывает долгоживущие Crew, разовые pipeline-run'ы и судейские
`run-derby:*` run'ы вперемешку. **Pipelines** (библиотека `zori-flows/`) так же смешивает `mode: crew` и pipeline yml.
Предлагаю три сущности первого уровня. У каждой есть **шаблон** (сохранённое) и **исполнения** (run'ы):

| Сущность | Шаблон (сохраняется) | Исполнение | Жизненный цикл |
|---|---|---|---|
| **Team** | состав crew: участники, роли, harness/model, `crew:` настройки | Crew-run (долгоживущий, чат) | открыт, пока его не закроют |
| **Pipeline** | flow DAG (`zori-flows/*.yml`) | pipeline-run | заканчивается |
| **Research** (Experiment) | спецификация эксперимента: армы × условия × повторы + судья | пачка pipeline-run'ов + один judge-run → **Derby report** | серия исполнений, их можно сравнивать |

Research **не вводит новый движок**. Эксперимент — это рецепт поверх того, что уже есть: N pipeline-run'ов
плюс `zori derby --runs` на выходе. Новое здесь — сохраняемая спецификация и **provenance** (какой run к какому эксперименту,
триалу и арме относится).

## 1. Решения

### 1.1 Сначала provenance, потом UI

Сейчас никак не понять, что run порождён экспериментом или что judge-run сравнивает конкретные run'ы. Есть только flow_name
`run-derby:<name>`, а на это опираться хрупко. Добавляем в `RunState` необязательное поле:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub origin: Option<RunOrigin>,

#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RunOrigin {
    Template { path: String, digest: String },              // запущен из сохранённого flow/team
    Experiment { id: String, exec: String, arm: String, trial: u32, condition: Option<String> },
    Judge { experiment: Option<String>, exec: Option<String>, runs: Vec<String> },  // run-derby
}
```

Поле аддитивное, у старых run'ов `None`. Классификация legacy-run'ов: `RunKind::Crew` → Teams, flow_name `run-derby:*` → Research,
остальное → Pipelines. `list_runs` отдаёт `origin` и вычисленный `section: team|pipeline|research`, чтобы фронт не дублировал правило.

### 1.2 Team — сохраняемый шаблон

Crew-flow уже сериализуется (`husky::snapshot_yaml` → `<run>/flow.yml`), но обратного пути в библиотеку нет. Нужно:
- действие **Save team** (`POST /api/flows/save` с `mode: crew`) и **Start team from template**. Второе уже работает через open flow `mode: crew`;
- библиотека `/api/flows` возвращает `mode` для каждого файла, чтобы фронт делил Teams и Pipelines. Каталог не трогаем:
  остаётся один `zori-flows/` (D11: проектные шаблоны лежат в проекте). Отдельные подпапки не делаем, раз `mode:` уже есть в файле.

### 1.3 Experiment spec (Research) — форма, но не финал

Отдельный файл `zori-flows/experiments/<name>.yml`, `mode: experiment`. Набросок, поля обсуждаются:

```yaml
name: fix-flaky-tests
mode: experiment
arms:                                   # что сравниваем: flow + переопределения
  - id: codex-solo
    flow: ../fix-bug.yml
    overrides: { fleet: codex-high }    # fleet/harness/model/skills/inputs
  - id: claude-review
    flow: ../fix-bug-with-review.yml
trials: 3                               # повторы каждой армы → condition = arm id
inputs: { issue: "..." }                # общий вход для всех арм
judge:                                  # = аргументы zori derby --runs
  preset: derby                         # fleet husky preset (ADR run-derby §7 K1)
  check: cargo test -q
  check_repeats: 3
  rubric: default                       # или in: ...
max_parallel: 2
```

Исполнение (`zori experiment run <file>` или кнопка Run): материализовать `arms × trials` pipeline-run'ов с `origin: Experiment`,
дождаться терминальных статусов, затем вызвать существующий `cmd_derby` с `--label run=arm` и `origin: Judge`.
Каждое исполнение получает `exec` id, поэтому эксперимент можно перезапускать и сравнивать исполнения между собой.

Отвергнуто:
- *Эксперимент как один большой flow с `arm:`-сабграфами (P2).* Так эксперимент привязан к одному run'у и одному worktree-корню,
  повторы не изолированы, а N×K узлов замусоривают canvas. P2 остаётся для внутрирановых сравнений.
- *Новый RunKind::Experiment с собственным раннером.* Это дубль планировщика, watchdog и retries. Оркестратор, который
  запускает обычные run'ы, проще и наследует D20 failover.

### 1.4 UI-раскладка (для @designer, когда дойдёт)

Левая навигация: **Teams · Pipelines · Research · Fleet · Artifacts**. «Runs» как отдельный пункт уходит:
- **Teams** — живые/недавние Crew сверху, ниже шаблоны команд;
- **Pipelines** — история pipeline-run'ов, ниже шаблоны. Run'ы с `origin: Experiment` по умолчанию скрыты, их можно включить фильтром;
- **Research** — эксперименты → исполнения → Derby report (уже готовый `web/derby.js`) плюс сравнение исполнений.
  Legacy `run-derby:*` попадают сюда.
- Поиск ⌘K и «Recent» сквозные, ищут во всех секциях.

## 2. Фазы

| Фаза | Содержание | Зависит от решений по экспериментам? |
|---|---|---|
| **P0** | `RunOrigin` (Template/Judge) + `section` в `list_runs`; `mode` в `/api/flows`; навигация Teams/Pipelines/Research(legacy run-derby); Save team | **нет**, можно делать сейчас |
| **P1** | Experiment spec + валидация + `zori experiment run` (CLI-first), `origin: Experiment` | да: поля spec, overrides |
| **P2** | Research UI: страница эксперимента, история исполнений, агрегаты между исполнениями | да: какие метрики сравнивать |

## 3. Открытые вопросы (к оператору, когда начнутся эксперименты)

1. Что варьируют армы: только fleet/harness/model/skills или ещё сам flow (разные DAG)? В черновике разрешено и то и другое.
2. Нужен ли человек в цикле внутри эксперимента (`approve`, ASK), или эксперимент headless и ASK = fail?
3. Workspace: каждая арма с чистого HEAD одного коммита (фиксированный `base_ref` в spec — это воспроизводимость) или с текущего checkout?
4. Бюджет: лимит стоимости и времени на исполнение и поведение при quota (D20: failover в экспериментах, скорее всего, `off`,
   иначе смешиваются условия).
5. Что считать результатом исполнения: только Derby verdict или ещё таблица метрик (secs/cost/check pass-rate) без судьи?

## 4. Риски

- Run'ы экспериментов раздуют `zori-runs/`. Нужна связка с `zori gc` (D18) по `origin.exec`.
- Если скрыть experiment-run'ы из Pipelines, потеряется отладка. Нужен явный переход «исполнение → его run'ы».
- Классификация legacy по flow_name эвристична, но нужна только для старых run'ов.
