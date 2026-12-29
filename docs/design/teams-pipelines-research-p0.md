# P0: Teams / Pipelines / Research — контракт реализации

Источник: [ADR teams-pipelines-research](teams-pipelines-research.md) §1.1, §1.2, §1.4, §2. Оператор подтвердил P0 2026-12-29.
P0 **не** включает experiment spec, `zori experiment run` и `RunOrigin::Experiment` (это P1).

## B. Backend (`@backend`)

### B1. `RunOrigin` в `RunState` (`src/state.rs`)
```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub origin: Option<RunOrigin>,

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RunOrigin {
    /// Booted from a saved flow file (team or pipeline template).
    Template { path: String },
    /// A `zori derby --runs` judge run.
    Judge { runs: Vec<String>, name: Option<String> },
}
```
- Поле аддитивное, старые `state.json` читаются как `None`. Не забыть raw-deserialize shim (`RawRunState` около l.1347).
- `Template` ставится при boot из файла: `POST /api/runs {path}`, `zori run <file>`, open crew flow из библиотеки.
  `path` записывается **относительно `flows_root`**, если файл лежит внутри него, иначе как абсолютный путь.
  Boot из canvas без файла даёт `None`.
- `Judge` ставит `cmd_derby` (`src/main.rs:1565`): `runs` = сравниваемые run id, `name` = `--name`.
- Вариант `Experiment` в P0 **не добавлять**, он появится в P1.

### B2. `section` в `RunSummary` (`src/ui/runs.rs::list_runs`)
Добавить `origin: Option<RunOrigin>` и `section: "team" | "pipeline" | "research"`. Правило в одной функции `RunState::section()` с unit-тестами:
1. `kind == Crew` → `team`;
2. `origin == Judge` → `research`;
3. legacy: `origin == None && flow_name.starts_with("run-derby:")` → `research`;
4. остальное (`Pipeline`, `Chat`) → `pipeline`. Planner-чат собирает пайплайны.

Фронт классификацию **не дублирует**.

### B3. `mode` в `/api/flows` (`src/ui/catalog.rs::list_flows`)
Каждая запись получает `"mode": "crew" | "pipeline" | "experiment" | null`. Значение берётся из поля `mode` YAML; отсутствует → `pipeline`;
файл не парсится → `null`, но запись всё равно отдаётся. Разбор лёгкий: `serde_yaml::Value`, только верхний ключ, без husky expand.
`experiment` резервируется на P1, сейчас просто пробрасывается как есть.

### B4. Save team
`POST /api/runs/:id/crew/save {name?: string, overwrite?: bool}` → `{path}`.
- Берёт `<run>/flow.yml` (snapshot), чистит рантайм-поля, если они там есть, и пишет `flows_root/<name|flow_name>.yml` с `mode: crew`.
- Существующий файл без `overwrite` → 409 `flow_exists`. Имя валидируется так же, как в `save_flow`: без `/`, без `..`.
- Проверка: сохранённый файл проходит `validate_flow_spec` и поднимается через open → New Crew. Нужен round-trip тест.
- Документация: раздел «Saving a team» в `docs/crew.md`, `RunOrigin` в `docs/runs.md`, обновить `docs/console.md`.

## F. Frontend (`@frontend`)

### F1. Навигация (`web/app.js` rail)
`Runs · Fleet · Pipelines · Artifacts` → **`Teams · Pipelines · Research · Fleet · Artifacts`**.
- Хоткеи: ⌥1 Teams, ⌥2 Pipelines, ⌥3 Research, ⌥4 Fleet, ⌥5 Artifacts. Старое значение `left: 'runs'` из сохранённого UI-state мигрирует в `'pipelines'`.
- **Teams**: блок «Active» (run'ы с `section === 'team'`, сортировка как сейчас, `crewBadge`), ниже «Templates» (`/api/flows` с `mode === 'crew'`). Клик по шаблону = open flow → New Crew.
- **Pipelines**: «Recent runs» (`section === 'pipeline'`) с текущим поиском, ниже существующий компонент `Pipelines`, отфильтрованный по `mode !== 'crew' && mode !== 'experiment'`. Файлы с `mode === null` показывать с пометкой ⚠.
- **Research**: список `section === 'research'` (judge runs). Клик открывает run (там уже есть derby dashboard). Пустое состояние: короткий текст про `zori derby --runs` и ссылка на `docs/compare-and-derby.md`. Experiments придут в P1.
- Поиск ⌘K остаётся сквозным по всем секциям.
- Кнопки New Pipeline и New Crew не меняются.

### F2. Save team
В шапке/меню Crew-run'а действие **Save as team template…**: prompt имени (по умолчанию flow_name) → `POST /api/runs/:id/crew/save`.
На 409 спросить про перезапись и повторить с `overwrite: true`. После успеха обновить `/api/flows`.

### F3. Phone
`web/phone.js`: тот же фильтр по `section` в виде трёх табов/сегментов над списком run'ов. Минимально, без новой навигации.

### F4. Тесты
Unit: фильтр секций, миграция `left: 'runs'`, фильтр библиотеки по `mode`, обработка 409 в save team. e2e: обновить селекторы rail в существующих desktop e2e.

## Порядок и синхронизация
Backend и frontend работают параллельно по этому контракту. Пока B2/B3 не смержены, frontend держит fallback:
`section` вычисляется по `kind` и flow_name, `mode` отсутствует → `pipeline`. После мержа fallback удаляется.
Финальная проверка — `@qa`.
