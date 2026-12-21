# ADR: Zori Crew — режим постоянной команды агентов

- **Статус:** Proposed (этап проектирования; готово к утверждению оператором перед Run B)
- **Дата:** 2026-12-21
- **Базовая ревизия:** `main` (`v0.7.11`)
- **Связанные решения:** D1, D3, D6, D7, D9, D10, D11, D12, D13, D14, D15, D17, D18 (`.omut/decisions.md`)
- **Область:** параллельный режиму Pipeline (DAG) долгоживущий режим **Crew** — постоянная команда разнородных CLI-агентов с общим Team Chat, структурированным межагентным взаимодействием (`ask`/`handoff`/`reply`), публикацией артефактов, сохранением сессий и истории между перезапусками.

---

## Содержание

1. [Обзор фактической архитектуры и карта переиспользования](#1-обзор-фактической-архитектуры-и-карта-переиспользования)
2. [Проверка согласованных гипотез по коду](#2-проверка-согласованных-гипотез-по-коду)
3. [Модель данных, персистентность и обратная совместимость](#3-модель-данных-персистентность-и-обратная-совместимость)
4. [Точные контракты: HTTP API, SSE, CLI `zori crew`, формат промпта](#4-точные-контракты-http-api-sse-cli-zori-crew-формат-промпта)
5. [Встроенный скилл `zori-crew` и поведение для harness без resume](#5-встроенный-скилл-zori-crew-и-поведение-для-harness-без-resume)
6. [Семантика планировщика Crew](#6-семантика-планировщика-crew)
7. [Управление контекстом и восстановление графа выполнения](#7-управление-контекстом-и-восстановление-графа-выполнения)
8. [Выделение общего ядра исполнения (`ExecutionCore`) из `exec_once`](#8-выделение-общего-ядра-исполнения-executioncore-из-exec_once)
9. [UI/UX: Desktop и Phone](#9-uiux-desktop-и-phone)
10. [Детальный план Run B и тест-план](#10-детальный-план-run-b-и-тест-план)
11. [Риски, открытые вопросы к оператору и границы вне MVP](#11-риски-открытые-вопросы-к-оператору-и-границы-вне-mvp)

---

## 1. Обзор фактической архитектуры и карта переиспользования

Zori — локально-ориентированный Rust CLI и встроенная web-консоль (Preact + htm, нативные ES-модули без бандлера, D14). Вся система построена вокруг единого движка исполнения `TrackedRun` (D13), одного дерева артефактов на run (D7), компактного браузерного SSE-потока с ленивой подгрузкой деталей (`v0.7.4`–`v0.7.7`) и scoped per-node агентских токенов (`v0.7.0`).

### 1.1 Ключевые опоры в существующем коде

| Подсистема | Файлы и ключевые точки | Фактическое устройство |
|---|---|---|
| Конфигурация и валидация | `src/config.rs:20-73` (`Flow`), `src/config.rs:209-316` (`Task`), `src/dag.rs:73-163` (`build_plan`), `src/runner/planning.rs:27-46` (`plan`), `src/ui/spec.rs:59-108` (`validate_flow_spec`) | `Flow` и `Task` сериализуются/десериализуются через serde без `deny_unknown_fields`, с `skip_serializing_if` для чистых YAML. `validate_flow_spec` требует непустой `in` при пустом `depends_on` (`src/ui/spec.rs:75-80`). |
| Состояние и offload-журнал | `src/state.rs:1207-1244` (`RunState`), `src/state.rs:913-1003` (`TaskNode`), `src/state.rs:167-285` (`SessionRef`), `src/state.rs:403-417` (`AttemptSpan`), `src/state.rs:1195-1203` (`AgentMessage`), `src/state.rs:1554-1629` (`DetailEvent`), `src/state.rs:3991-4012` (`compact_state_json`) | Тяжёлые поля (`turns`, `thoughts`, `tool_calls`, `output`, `stderr`) выгружаются в `<run>/tasks/<node>/activity.jsonl` + `.index` (`src/state.rs:1687-1723`); после перехода ноды в terminal payload эвиктится из RAM и `state.json`. **Важно:** `DetailEvent` и `AttemptSpan` сейчас не содержат номера/nonce попытки и границ среза. |
| Исполнение и адаптеры | `src/runner/run.rs:8-71` (`TrackedRun`), `:1274-1415` (`drive`), `:1467-1482` / `:1486-1812` (`exec`/`exec_inner`), `:2548-3793` (`exec_once`, ~1246 строк), `:3796-3843` (`persist_attempt`), `:3870-3899` (`commit_attempt`); `src/runner/exec.rs:4-150`; `src/runner/capture.rs:82`; `src/runner/acp.rs:943-1210`; `src/runner/acp_exec.rs:899-1640`; `src/connectors.rs:195-198, 264-640, 1281-1617` | Встроенных harness **10** (`coddy`, `codex`, `opencode`, `claude`, `pi`, `qwen`, `agy`, `devin`, `echo`, `prompt`, `src/connectors.rs:195-198`). План resume реализован для всех агентских harness (`resume_plan_with_options` `src/connectors.rs:1376`, `resumable()` `src/runner/exec.rs:98-113`), при этом `echo` использует синтетический steering, а `SessionRef::Transcript`/`Opaque` отклоняются в нативном resume (`src/connectors.rs:1608, 1611`). **Факт:** ACP используют только `opencode` и `devin` (`agy` — JSONL CLI, `acp: false`, `src/connectors.rs:542-589`). И CLI, и ACP завершают дочерний процесс после каждого хода (`src/runner/acp_exec.rs:1356-1374`). |
| Рабочие директории и Git | `src/runner/paths.rs:21-534`, `src/runner/worktree.rs:19-748`, `src/runner/env.rs:4-97`, `src/artifacts.rs:228-450, 572-589` | `RunDirs` (`src/artifacts.rs:228-450`) владеет `<run>/tasks/<task>/<nonce>/{prompt.txt,out.txt,err.txt,meta.json}`, `zori-owned/{tmp,build,inventory}`, `manifest.json`. `worktree.rs:19-39` задаёт `CAPTURE_GENERATED_RULES` (18 сгенерированных директорий). Временный `GIT_INDEX_FILE` сейчас используется **только** в `Worktree::publish` (`worktree.rs:655-679`), тогда как путь захвата (`capture`/`capture_contents`, `worktree.rs:573-646`) пишет `git add -AN` в реальный `.git/index` (`:619`), а общий git-хелпер (`worktree.rs:931-948`) очищает `GIT_INDEX_FILE`. По умолчанию `workspace: None` в Pipeline включает worktree (`src/runner/paths.rs:96-98, 420-423`). |
| Авторизация и runtime CLI | `src/control.rs:28-341` (`AgentScope`, `AgentClaims`, `AgentTokenStore`, `agent_route_allowed`); `src/ui/auth.rs:42-81` (`auth_guard`); `src/cli_runtime.rs:23-592, 767-2104`; `src/main.rs:135-580` | Токены агентов — 256-bit random opaque `zori_node_*` в памяти (SHA-256), живут через RAII `IssuedAgentToken` ровно на время одной попытки (инъекция env `src/runner/run.rs:3283-3315`, drop `run.rs:3404`), проверяются даже при `--no-auth` (`src/ui/auth.rs:53-71`). |
| Скиллы, Fleet, Huskies, Team Context | `src/skills.rs:48-321`, `src/fleet.rs:34-259`, `src/husky.rs:11-252`, `src/team.rs:16-464`, `skills/zori-team.md` | Скиллы 100% provider-agnostic (`# Skill: <name>` в `src/skills.rs:116-118`, встраиваются в текст промпта в `src/runner/prompt.rs:23-97`, никаких `skill_paths` в `connectors.rs`). Поиск слоями (`Resolver::for_flow`, `src/skills.rs:147-161`): `flow.skills_dirs` → `zori-skills/` → `~/.zori/skills/` → `include_str!` built-ins. |
| Watchdog, ASK, Inbox | `src/watchdog.rs:30-369`, `src/watchdog/activity.rs:16-159`, `src/runner/questions.rs:3-49`, `src/runner/run.rs:2407-2544` | `watchdog.rs` и `watchdog/activity.rs` полностью не зависят от DAG (работают по одной попытке: `ASK:`/`:366`, `ASK_INLINE:`/`:368`, `extend_on_progress` +10 мин, nudges/retry=1 `:58-59`, `permission_mode`). |
| GC и перезапуск | `src/gc.rs:287-1050, 2291-3034`; `src/ui/router.rs:470-539` (`settle_shutdown`); `src/ui/runs.rs:911-1250` (`spawn_persister`, `load_run`) | `gc.rs` не имеет исключения для `is_chat`/Crew (`RunStateMeta` в `src/gc.rs:950-960` даже не читает `is_chat`). `load_run` (`src/ui/runs.rs:1109-1155`) переводит все нетерминальные ноды в `Stale` и не автозапускает run. |
| Web UI | `web/store.js` (1401 LOC), `web/app.js` (841 LOC), `web/desktop.js` (122 LOC), `web/canvas.js` (417 LOC), `web/graph.js` (398 LOC), `web/panels.js` (1813 LOC), `web/node-transcript.js` (380 LOC), `web/md.js` (189 LOC), `web/phone.js` (620 LOC) | `store.js` делит чаты и обычные запуски по `r.chat_title` (5 мест), не знает `is_chat`. `NodePanel` имеет 3 вкладки (`Chat`/`Settings`/`Artifacts`, `web/panels.js:881, 958`), не умеет показывать конкретную попытку, а внутри `Artifacts` секция серверных «Run files» скрыта на телефоне (`web/panels.js:841-844`, `desktop=${!phone}` на `:978`). `md.js:39-43` пропускает только `http(s):`/`mailto:`. |

### 1.2 Карта переиспользования

| Категория | Компоненты | Что делаем и почему |
|---|---|---|
| **Берём как есть** | `src/connectors.rs` (резолв, `plan_with_mode`, `resume_plan_with_options`, JSONL-парсеры), `src/runner/capture.rs`, `src/runner/acp.rs`, `src/runner/acp_exec.rs`, `src/runner/groups.rs`, `src/watchdog.rs`, `src/watchdog/activity.rs`, `src/runner/questions.rs`, `src/fleet.rs`, `src/husky.rs`, `src/ui/auth.rs`, `src/ui/guard.rs`, `web/md.js` (базовый рендерер), `web/node-transcript.js` (`TurnBlock`, `useFollowTail`, `AskCard`, `FailureCard`, `SystemLine`) | Полностью готовы для одиночных запусков агентов без DAG-зависимостей; не дублируем ни один адаптер harness, процесс-группу, watchdog или рендерер диалога. |
| **Расширяем обратно-совместимо** | `src/config.rs` (`Flow.mode`, `Flow.crew`, `Task.role`), `src/state.rs` (`RunKind`, `RunState.crew`, `AttemptSpan` со срезом попытки, `compact_state_json`), `src/artifacts.rs` (`Manifest.kind`, `output.md`, `changes.diff`, `published/`), `src/control.rs` (`AgentScope::Crew`, `AgentClaims.invocation_id`, `agent_route_allowed`), `src/team.rs` (`CrewContext` рядом с `TeamContext`), `src/skills.rs` (`zori-crew` built-in), `src/gc.rs` (защита Crew), `src/cli_runtime.rs` + `src/main.rs` (`zori crew ...`), `src/runner/graph.rs` (редактирование idle-участников Crew без `wire`/`unwire`), `src/ui/{router,runs,control,spec}.rs`, `web/{store,app,desktop,canvas,graph,panels,node-transcript,phone}.js` | Сохраняет единую модель `RunState`/`Emitter`/SSE/auth/канваса, ноль параллельных «второго сервера» или «второго канваса». |
| **Выносим рефакторингом (без изменения поведения)** | `src/runner/core.rs` (`ExecutionCore` из `exec_once` в `src/runner/run.rs:2548-3793` + `persist_attempt` `:3796-3843`) | `exec_once` уже ~1246 строк и смешивает DAG-специфику (`collect_patch_deps`, Derby dossier) с общим циклом исполнения одного хода. Вынос не даёт раздувать `run.rs` и гарантирует единое поведение Pipeline и Crew. |
| **Новое** | `src/crew/` (`mod.rs`, `model.rs`, `scheduler.rs`, `context.rs`, `diff.rs`, `tests.rs`), `src/ui/crew.rs`, `skills/zori-crew.md`, `web/crew.js` (Team Chat, `@`-автодополнение, Reply, полоса активности, список артефактов Crew; зарегистрирован в `WEB_FILES` в `src/ui/router.rs:8`) | Изолирует предметную логику Crew (FIFO-очереди, `ask`/`handoff`/`reply`, бюджеты цепочек, цикл-детект, non-invasive `changes.diff` в общем `cwd`, Team Chat UI) от DAG-планировщика. |

---

## 2. Проверка согласованных гипотез по коду

| # | Гипотеза из ТЗ | Вердикт | Обоснование по фактическому коду и уточнение |
|---|---|---|---|
| **H1** | Crew = долгоживущий run в `runs_root`; участник = нода без `depends_on`; запуск = попытка (`r0`/`t<secs>`); `is_chat` → `kind: pipeline\|chat\|crew`; во flow `mode: pipeline\|crew`, у задачи `name` и `role`; правка через `patch_graph`/`update_node` | **Уточнена** | 1) `RunSummary` (`src/ui/runs.rs:3-14`) вообще не имеет поля `is_chat`/`kind`, а фронт определяет чаты по `r.chat_title` (`web/store.js:539`, `desktop.js:108`, `panels.js:23,1634`, `phone.js:68,419`) → добавляем `kind: RunKind` в `RunState`, `RunSummary`, `compact_state_json`, `Manifest`, сохраняя `is_chat` для обратной совместимости. 2) `Task` уже использует `id` как уникальный ключ (`src/config.rs:218`); вместо дублирующего поля `name` каноническим `@mention`-именем остаётся `Task.id` (в Crew валидируется как `^[a-z0-9][a-z0-9_-]{0,39}$`, без `.` и без зарезервированных `user`/`operator`/`system`/`all`) + добавляется `Task.role: Option<String>`. 3) `validate_flow_spec` (`src/ui/spec.rs:75-80`) запрещает пустой `in` при пустом `depends_on` → в `mode: crew` пустой `in` разрешён (роль + сообщения чата достаточны). 4) `update_pending_task_locked` (`src/runner/graph.rs:140-163`) разрешает правку ТОЛЬКО в статусе `Pending` → в Crew `POST /api/runs/:id/update-node` (`src/ui/control.rs:454`) разрешён для любого неактивного участника (`!status.is_active()`), при смене `harness`/`model` сбрасывает `node.session = None`. 5) `patch_graph` (`src/ui/control.rs:817`) сейчас отклоняет chat-runs (`src/ui/control.rs:823-828`) и безусловно вызывает `launch_added_nodes` (`src/ui/control.rs:842`) → для `RunKind::Crew` гейт `is_chat` остаётся только для `RunKind::Chat`, добавленные участники НЕ автозапускаются, а `wire`/`unwire` возвращают `400`. 6) `RunState::recompute_status` (`src/state.rs:1378-1408`) переводит run в `Failed`/`Stopped` при отказе одной ноды → для `RunKind::Crew` статус run отражает активность (`Running`, если есть активные/в очереди, иначе `Created`/`Completed` = idle), отказ одного запуска не «убивает» команду. |
| **H2** | `RunState.crew` хранит `CrewMessage`, `CrewInvocation`, очереди, бюджеты цепочек | **Уточнена** | В `state.json` `RunState.crew: Option<CrewState>` хранится полностью (тела сообщений ограничены 16 KiB, тяжёлые транскрипты живут в `activity.jsonl`, полные выводы — в `output.md`). Но **`compact_state_json` (`src/state.rs:3991-4012`) рассылается по `/ui-events` на каждый прогресс-тик (окно `compact_pump` 250 мс, `src/state.rs:4125`) и немедленно (`StateChange.urgent`, `src/state.rs:1453`, в обход окна на `src/state.rs:4132-4140`) при любом изменении `SemanticSignature`**, поэтому включение полной истории сообщений в SSE раздувало бы каждый фрейм до O(N) и вызывало бы шторм трафика при fan-out. Чтобы размер каждого SSE-фрейма оставался **строго O(1)**, в `/ui-events` передаём только компактную сводку `crew` (`version`, `auto_paused`, `queues`, `active_invocations`, `active_chains`, `messages_count`, `invocations_count`, `artifacts_count`), а сами сообщения/запуски догружаются инкрементально по курсору `GET /api/runs/:id/crew/messages?after_seq=N` и `GET /api/runs/:id/crew/invocations?after_seq=N` — точно по паттерну `node_details` (`v0.7.4`). |
| **H3** | Только структурированная маршрутизация; пользователь → `POST .../crew/messages` с `to[]`; агент → `zori crew say --to ... --ask\|--handoff --artifact ...`, `zori crew publish <file>`; финальный ответ = краткое `Message`, полный вывод = `output.md`; текст сервер не парсит | **Уточнена** | 1) В коде сейчас нет ни `output.md`, ни `changes.diff` — в `run.rs:3731` пишется `stdout.log`, `out.txt`/`err.txt` на `run.rs:3736-3737`, а патчи `changes.patch`/`delta.patch` пишутся в `src/runner/worktree.rs:742-743`; `artifact_file_kind` (`src/ui/runs.rs:462-471`) ограничен ровно 9 именами. В Crew на каждом запуске сохраняем `out.txt` (совместимость с `manifest.json`) **и** `output.md` (артефакт полного ответа), добавляем `output.md`/`changes.diff` в whitelist `artifact_file_kind` (плюс отдаём все Crew-артефакты, включая `published/*`, через отдельные маршруты `/crew/artifacts/:id`), а копии опубликованных файлов сохраняем в `tasks/<member>/<nonce>/published/<name>` в момент вызова CLI (снимок, защищённый от последующих правок). 2) В `AgentClaims` (`src/control.rs:62-69`) добавляем `AgentScope::Crew` и `invocation_id: Option<String>` (плюс CLI-удобство `ZORI_INVOCATION_ID` в env, не являющееся источником доверия), чтобы сервер брал автора и запуск строго из `AgentClaims` (anti-spoofing), а Crew-агенты не могли вызывать DAG `/spawn` и `/verdict`. 3) Если агент завершил ход без `zori crew say`, сервер публикует `result`/`reply` сообщение: если stdout ≤ 2000 символов — как есть, иначе краткий срез до 2000 символов + пометка `(полный вывод в output.md)` + ссылка на артефакт `output.md`. Агент также может явно задать краткий итог через `zori crew say --reply "<кратко>"` / `--result "<кратко>"`. Текст на `@mention` сервер никогда не парсит. |
| **H4** | `ask` не блокирует процесс harness: отправитель завершает ход, после ответа адресата zori резюмирует его сессию; `handoff` передаёт задачу | **Подтверждена и уточнена** | Полностью согласуется с `skills/zori-team.md:33` («Never wait behind self») и с тем, что все процессы (включая ACP, `src/runner/acp_exec.rs:1356-1374`) выходят после хода. Уточнены граничные случаи: (а) барьер для множественного `ask` в одном ходе (одно объединённое возобновление отправителя, когда все N адресатов ответят/упадут/остановятся); (б) проброс `fulfills_ask_id` при `handoff` (если B, спрошенный A, сделал `handoff` на C, то ответ C возобновит A); (в) при ошибке/стопе/удалении адресата `ask` отправитель всё равно возобновляется со структурированным системным уведомлением, а не висит вечно; (г) при удалении самого отправителя в `WaitingReply` его `AskWait` отменяется и барьер закрывается (§4.2.2). |
| **H5** | Встроенный скилл `zori-crew` (provider-agnostic) + `# Zori crew context` через `src/team.rs`; на resume — дельта; на новой сессии / без resume — последние K своих запусков + `zori crew history\|artifact` | **Подтверждена и уточнена** | В `src/connectors.rs` нет `skill_paths`, все скиллы уже 100% provider-agnostic через `# Skill: <name>` (`src/skills.rs:116-118`). **Важная находка в коде:** существующий `SessionRef::Transcript` (`src/runner/run.rs:3126-3160`, конкатенация на `:3147` без капа) рекурсивно склеивает `prompt.txt + out.txt` — в долгоживущем Crew это быстро переполнит контекст! Поэтому в Crew для harness без нативного resume (включая `conn.transcript_chat` и `SessionRef::Opaque`) вместо рекурсивного Transcript-replay используется **ограниченное скользящее окно** Crew (инструкции + `# Zori crew context` + сводки последних K=5 собственных запусков + дельта). Кроме того, учтён fallback `load_session → new_session` в ACP с эмиссией `RunEvent::Notice` (`src/runner/acp_exec.rs:1043-1121`). |
| **H6** | Планировщик `src/crew/`: FIFO на участника, ≤1 активный на участника, общий семафор `max_parallel`, `chain_id`, лимит автономных ходов, детект взаимного ожидания на `ask`, пауза, stop запуска/цепочки, watchdog/Inbox/`permission_mode` как есть, процесс не живёт между запусками | **Подтверждена и уточнена** | Проверено: `src/watchdog.rs` и `src/watchdog/activity.rs` на 100% DAG-независимы; `acp_exec.rs` завершает процесс после каждого хода. Уточнён собственный crew-дефолт `max_parallel = 2` (не наследуется unbounded `Semaphore::MAX_PERMITS` из `src/runner/run.rs:368-379`), порядок захвата ресурсов (`per-member` → `cwd RwLock` → `max_parallel Semaphore`), чтобы два writer-агента на одном `cwd` не могли голодать агента в другой директории, и семантика ретраев watchdog в Crew (повтор текущего триггера/handoff, а не `self.first_run` по `depends_on` из `src/runner/run.rs:1717`). |
| **H7** | Общий `cwd` + блокировка пишущих запусков на `cwd` (read-only параллельно), `git diff` до/после → `changes.diff`; per-member worktree — позже | **Уточнена** | 1) В `src/runner/paths.rs:96-98, 420-423` `workspace: None` по умолчанию означает `Worktree` — для `FlowMode::Crew` дефолт меняется на `Workspace::Flow` (общий `cwd`), при этом `workspace: task` остаётся доступным как opt-in. 2) Классификация read-only: одного `effective_permission_mode` (`src/runner/env.rs:58-72`) недостаточно, поскольку у `pi`/`echo`/`prompt` список `permission_modes` пуст (`src/connectors.rs:70, 484-485`) и они иначе всегда считались бы writer-ами. Вводим явный флаг `Task.read_only: bool` (с фолбэком на `effective_permission_mode == Some(PermissionMode::Plan)` только если `!conn.permission_modes.is_empty()`); read-only берёт `RwLock::read` на канонический `cwd` и пропускает снимок diff, writer берёт `RwLock::write`. Агенты в разных `cwd` не блокируют друг друга. 3) Существующий `worktree::capture`/`capture_contents` (`src/runner/worktree.rs:573-646`) делает `git add -AN` в реальный `.git/index` (`:619`) и диффает от `base` (`:634`) — в общем рабочем каталоге так делать нельзя! Пишем **новую** реализацию `src/crew/diff.rs` по образцу temp-index из `Worktree::publish` (`src/runner/worktree.rs:655-679`), используя `CAPTURE_GENERATED_RULES` (`worktree.rs:19-39`) и отдельный спавн `git` с явным `GIT_INDEX_FILE` (в обход скрабящего git-хелпера `worktree.rs:931-948`), не трогая `.git/index` пользователя и захватывая только изменения именно этого запуска даже в грязном репозитории. |
| **H8** | Вынести из `exec_once` (`src/runner/run.rs:2548-3793`) общее ядро исполнения без изменения поведения | **Подтверждена и детализирована** | Фактический диапазон `exec_once` (`src/runner/run.rs:2548-3793`, ~1246 строк) + `persist_attempt` (`:3796-3843`) + `commit_attempt` (`:3870-3899`, вызовы `:2919`, `:3788`). Выявлен критический нюанс: `reset_node` (`src/runner/run.rs:1183-1194`) сбрасывает `session`/`compare`/`derby`/`clear_details`/`exit_code`/`progress` (но **не** `output`/`stderr`), тогда как `output`/`stderr` перезаписываются в `exec_once` через `replace_output`/`replace_stderr` (`~run.rs:3770`, файлы `out.txt`/`err.txt` на `:3736-3737`), а история попыток ведётся через `Emitter::start_execution` (`src/state.rs:4963-4978`), `Emitter::end_execution` (`src/state.rs:4980-4989`) и `commit_attempt` (`run.rs:3870-3899`). В `ExecutionCore` вводится `ResetPolicy` (`PipelineFull` vs `CrewKeepHistory`), параметризующий всю эту цепочку. Так как участники Crew — это `TaskNode` в `RunState.nodes`, `ExecutionCore` продолжает работать напрямую с `&Emitter`, не ломая `capture.rs`, `acp_exec.rs` и `questions.rs`. |
| **H9** | Исключить crew-run из `src/gc.rs`; срез detail-журнала по попытке; `NodePanel` умеет показывать конкретную попытку | **Подтверждена и уточнена** | 1) В `src/gc.rs` сейчас нет исключения даже для `is_chat`. Единая fail-closed точка блокировки — `inspect_run_metadata` (`src/gc.rs:746`), автоматически покрывающая и dry-run, и `apply()`-ревалидацию (`src/gc.rs:2896-2920, 2937-2950`). 2) `AttemptSpan` (`src/state.rs:403-417`) и `DetailEvent` (`src/state.rs:1554-1629`) сейчас не хранят `nonce` и границы среза; кроме того, `DetailChannels::UI_DETAIL` (`src/state.rs:2488-2494`, используется в `src/ui/runs.rs:848`) пропускает `thoughts` и `tool_calls`. Решение: храним `nonce`, `invocation_id`, `[turn_start..turn_end)`, `[thought_start..thought_end)`, `[tool_start..tool_end)` в `AttemptSpan`, а `GET /api/runs/:id/nodes/:node/details?attempt=<nonce>` (`src/ui/runs.rs:778`) отдаёт срез с `DetailChannels::ALL` + файлы `out.txt`/`err.txt`/`prompt.txt`/`output.md`/`changes.diff` конкретной директории попытки (с расширением whitelist `artifact_file_kind`, `src/ui/runs.rs:462-471`, на `output.md`/`changes.diff` и отдельными роутами `/crew/artifacts/:id`). 3) В `NodePanel` (`web/panels.js:881, 958`) вкладки `Chat/Settings/Artifacts` есть и на телефоне, но секция серверных «Run files» внутри `Artifacts` на телефоне скрыта (`web/panels.js:841-844`, `desktop=${!phone}` на `:978`) — расширяем `NodePanel` селектором попытки, показом `tool_calls`/`thoughts`, предпросмотром `output.md`/`changes.diff`/опубликованных файлов на desktop и phone. |
| **H10** | UI: переключатель Pipeline/Crew; канвас без рёбер; карточка `@name`/роль/статус/активность/метрики; Team Chat вместо планнера; Details → `NodePanel` на попытке; телефон — чат главный, полоса «кто работает», Stop запуска/цепочки, ящик артефактов | **Подтверждена и уточнена** | Проверено по `web/{canvas,graph,app,panels,phone,md}.js`: 1) `graph.js:25-53` (`layout`) кладёт все ноды без `depends_on` в один горизонтальный ряд `y=0` → для Crew добавляем 2D-сетку (3–4 колонки) с сохранением ручных `pos`. 2) `web/md.js:39-43` режет не-HTTP ссылки — ссылки на артефакты и `@mention` рендерим структурными чипами из `msg.artifacts[]` и `msg.to[]`, сохраняя XSS-безопасность. 3) На телефоне в `usePhoneKeyboard` (`web/phone.js:246`) нужно добавить селектор `.crew-compose` для `.kb-open` компрессии клавиатуры. |
| **H11** | Вне MVP: автоопределение адресата, линии на канвасе, визуализация графа (только данные), конвертация в Pipeline, per-member worktree | **Подтверждена** | Данные графа выполнения (`trigger_message`, `parent_invocation`, `chain_id`, `reply_to`, `fulfills_ask_id`, `artifacts[]`, `invocation`) полностью фиксируются в `RunState.crew` и `manifest.json` уже в MVP — будущие визуализация и экспорт в Pipeline не потребуют миграции данных. |

---

## 3. Модель данных, персистентность и обратная совместимость

### 3.1 Расширение `Flow` и `Task` (`src/config.rs`)

```rust
/// Режим исполнения flow. По умолчанию Pipeline (обратная совместимость со всеми старыми flow.yml).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FlowMode {
    #[default]
    Pipeline,
    Crew,
}

impl FlowMode {
    pub fn is_pipeline(&self) -> bool { *self == Self::Pipeline }
    pub fn as_str(self) -> &'static str {
        match self { Self::Pipeline => "pipeline", Self::Crew => "crew" }
    }
}

/// Настройки планировщика и лимитов Crew на уровне flow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CrewConfig {
    /// Максимум одновременно исполняемых запусков участников в Crew.
    /// По умолчанию 2 (Crew НЕ наследует семантику `None = Semaphore::MAX_PERMITS` из Pipeline).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    /// Максимум автономных переходов (ask + handoff + ask-reply) в одной цепочке от запроса пользователя.
    /// По умолчанию 12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_autonomous_hops: Option<u32>,
    /// Максимум глубины вложенных `ask` (цепочка A->B->C). По умолчанию 6.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ask_depth: Option<u32>,
    /// Максимум сообщений в очереди одного участника. По умолчанию 32.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queue_per_member: Option<usize>,
    /// Сколько последних собственных запусков включать в контекст новой сессии / без resume. По умолчанию 5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_window: Option<usize>,
    /// Автоматически подключать встроенный скилл `zori-crew` (по умолчанию `true`; `Some(false)` отключает).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<bool>,
    /// Стартовать ли с паузой автокоммуникации (false по умолчанию).
    #[serde(default, skip_serializing_if = "is_false")]
    pub auto_paused: bool,
}
```

Изменения в `Flow` (`src/config.rs:20-73`):
- `#[serde(default, skip_serializing_if = "FlowMode::is_pipeline")] pub mode: FlowMode`
- `#[serde(default, skip_serializing_if = "Option::is_none")] pub crew: Option<CrewConfig>`

Изменения в `Task` (`src/config.rs:209-316`):
- `#[serde(default, skip_serializing_if = "Option::is_none")] pub role: Option<String>` — описание роли и компетенций участника (используется в Team Context, карточке канваса, подсказках `@`-автодополнения; в `Husky` `src/husky.rs:11-28` можно также наследовать `role` из `husky.description`, если `task.role` не задан).
- `#[serde(default, skip_serializing_if = "is_false")] pub read_only: bool` — явная пометка read-only участника для `cwd`-блокировки и пропуска захвата `changes.diff` (см. §6.2; особенно важно для harness без `permission_modes`, таких как `pi`, `echo`, `prompt`).
- `Task.id` (`src/config.rs:218`) — канонический идентификатор участника для `@mention` (`@backend`, `@architect`).
- `Task.in_field` — `#[serde(rename = "in", default)]` (добавляем `#[serde(default)]`, чтобы в Crew YAML поле `in:` можно было опустить; для Pipeline валидатор `validate_flow_spec` по-прежнему требует непустой `in` при пустом `depends_on`!).

**Правила валидации для `FlowMode::Crew`** (`src/ui/spec.rs:59-108`, `src/runner/planning.rs:27-46`, `src/runner/graph.rs:200-319`):
1. `flow.name` не пуст; `flow.tasks` может содержать ≥ 1 участника (или 0 для пустой только что созданной команды через `POST /api/crews`, если пользователь сначала создал Crew и добавляет участников на канвасе — см. §4.1).
2. Каждый `task.id` уникален и соответствует `^[a-z0-9][a-z0-9_-]{0,39}$` (lowercase, без `.`, не входит в зарезервированный список `["user", "operator", "system", "all", "self"]`). *Примечание:* в Pipeline `Task.id` сейчас не валидируется по символам на этапе плана (`src/dag.rs:86-114` режет только пустые/дубли/unknown, а `src/runner/graph.rs:244` допускает `.`, `-`, `_`; пути на диске уже защищены `sanitize_component` в `src/artifacts.rs:90-102`). Поэтому запрет `.` и regex реализуются строго в Crew-валидаторе, не ломая старые Pipeline-флоу.
3. **Запрещены в Crew:** непустой `depends_on`, ссылки `${steps.*}` в `in`/`out`, поля `reviews`/`continues`/`spawned_by`, `view: compare|derby`, `orchestration` с `mode != manual`.
4. `task.role` (если задан) ≤ 500 символов; `task.harness` обязателен (после раскрытия `husky`) и должен резолвиться через `connectors::resolve`; при заданном `model` требуется `conn.supports_model`.
5. `dag::build_plan` в Crew-режиме не вызывается (или возвращает плоский `levels = vec![sorted_ids]` без DAG-валидации).

### 3.2 Расширение `RunState`, `TaskNode`, `AttemptSpan` (`src/state.rs`)

```rust
/// Тип запуска, обобщающий исторический флаг `is_chat: bool`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunKind {
    #[default]
    Pipeline,
    Chat,
    Crew,
}
```

**Совместимость `kind` ↔ `is_chat` при десериализации `RunState` (`src/state.rs:1207-1244`):**
- В `RunState` присутствуют оба поля:
  - `#[serde(default, skip_serializing_if = "RunKind::is_pipeline")] pub kind: RunKind`
  - `#[serde(default)] pub is_chat: bool` (сохраняем для всех старых CLI/тестов/клиентов)
  - `#[serde(default, skip_serializing_if = "Option::is_none")] pub crew: Option<CrewState>`
- В `RunState::normalize_kind(&mut self)` (вызывается в custom `Deserialize` или сразу после десериализации, аналогично `SessionRef` в `src/state.rs:203-285` и `PendingAction` в `src/state.rs:687-771`):
  - Если `kind == RunKind::Pipeline && is_chat == true` → `kind = RunKind::Chat` (миграция старых `state.json` чатов!).
  - Если `kind == RunKind::Chat` → `is_chat = true`.
  - Если `kind == RunKind::Crew` → `is_chat = false`, `crew.get_or_insert_with(CrewState::default)`.
- В `TaskNode` (`src/state.rs:913-1003`, `session` на `:953`):
  - `#[serde(default, skip_serializing_if = "Option::is_none")] pub role: Option<String>` (копируется из `Task.role` при создании и `update-node`, чтобы карточка на канвасе и `compact_node_json` не требовали `/flow` для отображения роли).
  - `#[serde(default, skip_serializing_if = "Option::is_none")] pub resumable: Option<bool>` (кешируется при создании/обновлении участника из `conn`: `!conn.transcript_chat && conn.steerable()` — используется в `compact_node_json` для бейджа stateless-harness без лишних резолвов в `compact_pump`).
- В `AttemptSpan` (`src/state.rs:403-417`):
  ```rust
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub nonce: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub invocation_id: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub turn_start: Option<usize>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub turn_end: Option<usize>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub thought_start: Option<usize>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub thought_end: Option<usize>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub tool_start: Option<usize>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub tool_end: Option<usize>,
  ```
  Все поля `Option` с `#[serde(default, skip_serializing_if = "Option::is_none")]` → 100% совместимость со старыми `state.json`! Заполняются в `Emitter::start_execution_attempt` (расширение `Emitter::start_execution` в `src/state.rs:4963-4978`) и закрываются в `Emitter::end_execution` (`src/state.rs:4980-4989`) / `commit_attempt` (`src/runner/run.rs:3870-3899`, вызовы `:2919`, `:3788`) и при восстановлении в `load_run` (`src/ui/runs.rs:1141`).

### 3.3 Схема `CrewState` (`src/crew/model.rs`, встроена в `RunState.crew`)

```rust
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrewState {
    /// Версия Crew-состояния (инкрементируется на любое изменение сообщений/запусков/очередей/паузы).
    #[serde(default)]
    pub version: u64,
    /// Монотонный счётчик для генерации id (msg-1, inv-1, chain-1, art-1, ask-1).
    #[serde(default)]
    pub next_seq: u64,
    /// Пауза автокоммуникации: новые агентские ask/handoff/reply ставятся в очередь, но не запускаются.
    #[serde(default)]
    pub auto_paused: bool,
    /// Применённые настройки Crew (копия из Flow.crew с разрешёнными дефолтами).
    #[serde(default)]
    pub config: ResolvedCrewConfig,
    /// Хронологическая лента Team Chat (каждое сообщение имеет монотонный seq).
    #[serde(default)]
    pub messages: Vec<CrewMessage>,
    /// Реестр всех запусков участников (каждый запуск привязан к попытке в tasks/<member>/<nonce>/).
    #[serde(default)]
    pub invocations: Vec<CrewInvocation>,
    /// Реестр артефактов Crew (output.md, changes.diff, опубликованные файлы).
    #[serde(default)]
    pub artifacts: BTreeMap<String, CrewArtifact>,
    /// Активные и завершённые цепочки (от каждого пользовательского запроса).
    #[serde(default)]
    pub chains: BTreeMap<String, CrewChain>,
    /// FIFO-очереди ожидающих запусков по участникам (значения — invocation_id).
    #[serde(default)]
    pub queues: BTreeMap<String, Vec<String>>,
    /// Ожидания ответов на `ask` (барьеры для возобновления отправителя).
    #[serde(default)]
    pub ask_waits: BTreeMap<String, AskWait>,
}
```

Детальные структуры:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrewMessageKind {
    User,     // Сообщение оператора с явным to[]
    Ask,      // Консультация агента к коллеге (отправитель ждёт ответ)
    Handoff,  // Передача задачи агентом коллеге
    Reply,    // Ответ коллеги на ask
    Result,   // Финальный ответ агента оператору (или итоговая публикация)
    System,   // Системное событие (пауза, стоп, исчерпан бюджет, цикл, ошибка)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewMessage {
    pub id: String,                          // "msg-<seq>"
    pub seq: u64,                            // монотонный порядок для курсора ?after_seq=
    pub author: String,                      // "user" | "system" | "<member_id>"
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,                     // адресаты ("user" или список member_id)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,            // msg_id, на которое дан ответ
    pub kind: CrewMessageKind,
    pub body: String,                        // краткий текст (≤ 16 KiB)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,              // список artifact_id из CrewState.artifacts
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation: Option<String>,          // invocation_id, породивший это сообщение
    pub chain_id: String,                    // "chain-<seq>"
    pub created_at: u64,                     // unix secs
    /// Компактные метрики породившего запуска (денормализованы для быстрого рендера сообщения).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<CrewMessageMetrics>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewMessageMetrics {
    pub status: String,                      // "done" | "failed" | "stopped" | "waiting-reply"
    pub elapsed_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_nonce: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvocationStatus {
    Queued,          // В FIFO-очереди участника (или ждёт снятия auto_paused)
    Running,         // Выполняется (или ждёт cwd lock / max_parallel)
    WaitingOperator, // Припаркован на ASK: к оператору (Inbox)
    WaitingReply,    // Завершил ход, отправив 1..N ask, ждёт ответов коллег
    Done,            // Завершён успешно
    Failed,          // Ошибка исполнения / таймаут / драйвер
    Stopped,         // Остановлен оператором или shutdown
    Cancelled,       // Отменён в очереди (stop chain / remove member)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InvocationTrigger {
    User,            // Обращение пользователя
    Ask,             // Входящий вопрос коллеги
    Handoff,         // Переданная задача от коллеги
    AskResume,       // Возобновление отправителя после получения ответов на ask
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewInvocation {
    pub id: String,                          // "inv-<seq>"
    pub seq: u64,
    pub member: String,                      // member_id (= TaskNode.id)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_nonce: Option<String>,       // "r0" | "t179..." (заполняется при старте)
    pub trigger: InvocationTrigger,
    pub trigger_message: String,             // msg_id, запустившее этот вызов
    pub initiated_by: String,                // "user" | "<sender_member_id>"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_invocation: Option<String>,   // inv_id отправителя (для графа выполнения!)
    /// Если этот запуск отвечает на чей-то ask (включая транзитивный handoff), id этого AskWait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fulfills_ask_id: Option<String>,
    pub chain_id: String,
    pub hop_index: u32,                      // 0 для прямого ответа на user, +1 за каждый автономный шаг
    pub ask_depth: u32,                      // глубина вложенных ask
    pub fresh_session: bool,                 // true если запущен с чистой сессией (или нет resume)
    pub paused_by_gate: bool,                // true если удержан auto_paused
    pub status: InvocationStatus,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_artifacts: Vec<String>,        // artifact_id, переданные на вход
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,              // artifact_id, созданные этим запуском
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_message: Option<String>,      // msg_id финального сообщения
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub queued_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewArtifact {
    pub id: String,                          // "art-<seq>"
    pub name: String,                        // "output.md" | "changes.diff" | "design.md"
    pub path: String,                        // run-relative: "tasks/<m>/<nonce>/output.md" или ".../published/<name>"
    pub kind: String,                        // "output" | "diff" | "document" | "log" | "file"
    pub mime: String,                        // "text/markdown; charset=utf-8", "text/x-diff; charset=utf-8", ...
    pub bytes: u64,
    pub sha256: String,
    pub member: String,
    pub invocation_id: String,
    pub attempt_nonce: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrewChain {
    pub id: String,                          // "chain-<seq>"
    pub root_message: String,                // исходный msg_id пользователя
    pub autonomous_hops_used: u32,           // счётчик автономных переходов
    #[serde(default)]
    pub reserved_ask_resumes: u32,           // зарезервированные слоты для открытых барьеров ask-resume
    pub autonomous_hops_limit: u32,          // бюджет цепочки
    pub status: ChainStatus,                 // Active | Completed | Stopped | BudgetExhausted
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskWait {
    pub id: String,                          // "ask-<seq>"
    pub chain_id: String,
    pub asker_member: String,
    pub asker_invocation: String,            // запуск, в котором агент сделал --ask
    pub ask_message_id: String,
    pub ask_depth: u32,
    pub target_member: String,
    /// Текущий invocation, ответственный за ответ (меняется при handoff).
    pub target_invocation: String,
    pub status: AskWaitStatus,               // Waiting | Answered | Failed | Stopped | Cancelled
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reply_artifacts: Vec<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<u64>,
}
```

### 3.4 Раскладка на диске и артефакты Crew

Используется ровно то же дерево `<runs-root>/<run-id>/` (`src/artifacts.rs:1-25`):

```text
<runs-root>/<run-id>/
  state.json                        # RunState (kind: "crew", crew: { ... }, ноды без тяжёлых detail)
  manifest.json                     # Manifest (kind: "crew", история всех попыток и checksums)
  flow.yml                          # Актуальный снимок команды (сохраняется на каждое изменение состава/настроек)
  sessions/                         # Изолированные сессии coddy / pi
  zori-owned/                       # Временные каталоги и кэши сборок (D17)
  tasks/<sanitized-member>/
    work/                           # Опциональный scratch (если workspace: task)
    activity.jsonl                  # Полный журнал событий (turns, thoughts, tool_calls, output, stderr)
    activity.index                  # Индекс каналов
    <nonce>/                        # r0, t1797874565, t1797874565-2 — ровно один запуск CrewInvocation
      prompt.txt                    # Точный промпт/дельта этого запуска
      out.txt                       # Сырой stdout ответа (совместимость с manifest.json)
      output.md                     # Полный текстовый результат запуска (CrewArtifact kind="output")
      err.txt                       # stderr + диагностика
      stdout.log                    # Сырой JSONL-поток при ошибке/предупреждении
      meta.json                     # AttemptMeta (argv, env_keys, timings, prompt_sha256, invocation_id)
      changes.diff                  # Неинвазивный git diff до/после запуска (если не пуст; CrewArtifact kind="diff")
      diffstat.json                 # Статистика изменений changes.diff
      published/                    # Снимки файлов, переданных через `zori crew publish` или `--artifact`
        <sanitized-filename>
```

### 3.5 Миграция, совместимость и Retention GC (`src/gc.rs`)

1. **Старые `state.json`:** не содержат `kind` и `crew`. При десериализации `kind` принимает `Pipeline` (или `Chat`, если `is_chat: true`), `crew: None`, новые поля `AttemptSpan` и `TaskNode.role` — `None`. Ни один существующий тест или run не ломается.
2. **Старые `flow.yml`:** не содержат `mode`, `crew`, `role`. `Flow.mode` по умолчанию `Pipeline` и пропускается при сериализации (`skip_serializing_if = "FlowMode::is_pipeline"`).
3. **`Manifest` (`src/artifacts.rs:572-589`):** добавляем `#[serde(default, skip_serializing_if = "RunKind::is_pipeline")] pub kind: RunKind`.
4. **Retention GC (`src/gc.rs`):**
   - В `RunStateMeta` (`src/gc.rs:950-960`) добавляем `#[serde(default)] kind: RunKind`.
   - В `inspect_run_metadata` (`src/gc.rs:746`) сразу после чтения `state.json`/`manifest.json` проверяем: если `state.kind == RunKind::Crew` ИЛИ `manifest.kind == RunKind::Crew` (плюс fallback-проверка `flow.yml` на `mode: crew`, если `state.json` отсутствует), добавляем `protections.push("crew-run-protected".to_string())` и помечаем `terminal = false`.
   - Так как `plan_run_actions` (`src/gc.rs:2389`) и оба гейта ревалидации в `apply()` (`src/gc.rs:2896-2920`, `src/gc.rs:2937-2950`) требуют `protections.is_empty()`, **ни один Crew run (ни его каталог, ни кэши) не может быть удалён через `zori gc`** — в отчёте `zori gc` он всегда отображается как `protected` с причиной `crew-run-protected`.

---

## 4. Точные контракты: HTTP API, SSE, CLI `zori crew`, формат промпта

Контракт спроектирован так, чтобы `crew-backend` (codex) и `crew-ui` (agy) в Run B реализовывались **полностью параллельно** без расхождений в именах полей, путях и кодах ошибок.

### 4.1 Авторизация и скоупы (`src/control.rs`, `src/ui/auth.rs`)

1. **Новое право в `AgentScope` (`src/control.rs:41-59`):**
   - `AgentScope::Crew` (`"crew"`).
   - Для запусков внутри `RunKind::Crew` токен получает `scopes = [ReadRun, ReadFleet, Crew]` (и **НЕ** получает `Spawn`/`Feedback`).
2. **Расширение `AgentClaims` (`src/control.rs:62-69`):**
   - `pub invocation_id: Option<String>` (заполняется для Crew-запусков).
   - **Модель антиспуфинга:** единственным источником истины для автора, `run_id` и `invocation_id` на сервере является запись `AgentClaims` (поиск по `ZORI_TOKEN`; кросс-run-проверка уже реализована в `src/control.rs:307-313`: `if run_id != claims.run_id { return false }`). Сервер **никогда** не доверяет полям автора/`invocation_id` из тела запроса, заголовков или env дочернего процесса.
   - В env процесса дополнительно инжектируется `ZORI_INVOCATION_ID` (константа рядом с `src/control.rs:36-39`) исключительно как удобство/эвристика CLI (аналогично `ZORI_RUN_ID` в `src/cli_runtime.rs:1928`), а не как механизм безопасности. Новую переменную `ZORI_INVOCATION_ID` **обязательно включить** в существующий retain-список вычистки 4 переменных (`ZORI_RUN_ID`, `ZORI_NODE_ID`, `ZORI_ENDPOINT`, `ZORI_TOKEN`) в `src/runner/run.rs:3283-3292` (итого 5 очищаемых переменных перед перевыдачей на `:3291-3315`), чтобы она не протекала из родительского окружения в дочерние задачи без перевыдачи.
3. **Матрица доступа в `agent_route_allowed` (`src/control.rs:290-341`):**
   - Для агента с `AgentScope::Crew` (строго в рамках своего `claims.run_id`):
     - **Разрешено:**
       - `GET /api/runs/:id/crew/state`
       - `GET /api/runs/:id/crew/messages`
       - `GET /api/runs/:id/crew/invocations`
       - `GET /api/runs/:id/crew/artifacts`
       - `GET /api/runs/:id/crew/artifacts/:artifact_id`
       - `POST /api/runs/:id/crew/say` (автор и `invocation_id` берутся **строго из `AgentClaims`**, никогда из JSON!)
       - `POST /api/runs/:id/crew/publish` (автор и `invocation_id` берутся **строго из `AgentClaims`**)
       - + существующие read-only маршруты `ReadRun`/`ReadFleet` (`/api/agent/whoami`, `/api/runs/:id/team-context/:node`, `/api/runs/:id/flow`, `/api/fleet`, `/api/skills`, `/api/harnesses`).
     - **Запрещено (`403 Forbidden`):**
       - `POST /api/runs/:id/crew/messages` (только оператор!)
       - `POST /api/runs/:id/crew/pause` (только оператор!)
       - `POST /api/runs/:id/crew/chains/:chain_id/stop` (только оператор!)
       - `POST /api/runs/:id/crew/invocations/:inv_id/stop` (только оператор!)
       - `POST /api/runs/:id/crew/members/:member/reset-session` (только оператор!)
       - `POST /api/crews` (только оператор!)
       - `POST /api/runs/:id/{patch,update-node,stop,steer,rerun,spawn,verdict}` (только оператор; `spawn`/`verdict` запрещены в Crew).
       - Любые запросы к чужому `run_id` (`403`), истёкший/отозванный токен (`401`).

### 4.2 HTTP API: эндпоинты, JSON-контракты и коды ошибок

Все ошибки возвращаются в существующем формате `ApiError`: `{ "error": "<человекочитаемое сообщение>" }` (`src/ui/state.rs:167, 169-173`). Для структурированных отказов Crew (бюджет, цикл, неактивный участник) допускается дополнительное поле `code`: `{ "error": "...", "code": "cycle_detected" | "budget_exhausted" | ... }`.

#### 4.2.1 Создание и список Crew

- **`GET /api/runs`** (существующий, `src/ui/runs.rs:16`) — дополняется `kind`:
  ```json
  [
    {
      "run_id": "alpha-crew-1797874565000",
      "flow_name": "Alpha Crew",
      "kind": "crew",
      "status": "running",
      "created_at": 1797874565,
      "updated_at": 1797874610,
      "activity_at": 1797874610,
      "nodes": 3,
      "chat_title": null,
      "launched_run": null,
      "crew_active": 1,
      "crew_paused": false
    }
  ]
  ```
  *(Для `pipeline` и `chat` поля `crew_active`/`crew_paused` опускаются; `kind` всегда `"pipeline" | "chat" | "crew"`.)*

- **`POST /api/crews`** (новый, только оператор) — создать и зарегистрировать постоянную команду (альтернативно `POST /api/flows/boot` с `flow.mode = "crew"` делает то же самое без автозапуска задач):
  - **Запрос:**
    ```json
    {
      "name": "backend-squad",
      "cwd": "/srv/dev/my-project",
      "max_parallel": 2,
      "permission_mode": "bypass",
      "crew": {
        "max_parallel": 2,
        "max_autonomous_hops": 12,
        "max_ask_depth": 6,
        "max_queue_per_member": 32,
        "history_window": 5,
        "skill": true
      },
      "tasks": [
        {
          "id": "architect",
          "role": "System design, API contracts, architecture review",
          "harness": "codex",
          "model": "gpt-5.4",
          "in": "Focus on minimal, composable interfaces.",
          "skills": [],
          "permission_mode": "plan",
          "read_only": true,
          "pos": { "x": 0, "y": 0 }
        },
        {
          "id": "dev",
          "role": "Rust backend implementation and tests",
          "harness": "claude",
          "model": "claude-sonnet-4-6",
          "in": "",
          "pos": { "x": 340, "y": 0 }
        }
      ]
    }
    ```
  - **Ответ `201 Created`:** `{ "run_id": "backend-squad-1797874565000", "kind": "crew" }`
  - **Ошибки:** `400` (невалидное имя/id/harness/model, запрещённые DAG-поля, несуществующий `cwd`), `503` (shutdown).

#### 4.2.2 Управление составом и настройками участников (переиспользование существующих маршрутов)

- **`POST /api/runs/:id/patch`** (`src/ui/control.rs:817`) — в режиме `RunKind::Crew`:
  - **Гейт chat-runs:** сейчас `patch_graph` отклоняет chat-запуски (`src/ui/control.rs:823-828`). Для `RunKind::Crew` этот гейт должен пропускать Crew-запуски (отклоняя только `RunKind::Chat`).
  - `add`: добавляет участников в `Pending` (idle), **не вызывает `launch_added_nodes`** (`src/ui/control.rs:842`); валидирует Crew-id и запрет `depends_on`/DAG-полей.
  - `remove`: проверяет активность через `TaskStatus::is_active()` (`src/state.rs:83-88`, т.е. `Queued | Running | Supervising | Waiting`) — если активен, возвращает `409 Conflict`. Поскольку `WaitingReply` — это `InvocationStatus`, а не `TaskStatus` (после отправки `--ask` процесс завершился и `TaskStatus = Done`), `remove` **обязательно обрабатывает обе стороны `AskWait`**:
    - **(а) удаляемый участник является `asker_member`** с открытыми `AskWait` (его запуск в `WaitingReply` при `TaskStatus = Done`) → все его открытые `AskWait` переводятся в `AskWaitStatus::Cancelled`, барьер возобновления закрывается (удалённый участник **не** возобновляется, его `WaitingReply`-запуск помечается `Cancelled`), а все его записи в `crew.queues` отменяются (`Cancelled`).
    - **(б) удаляемый участник является `target_member`** открытых `AskWait` → эти `AskWait` переводятся в `AskWaitStatus::Cancelled`, а ожидающий `asker_member` возобновляется со структурированным системным уведомлением (`@<removed> was removed from the crew`).
    - Также отменяются любые оставшиеся `Queued`-записи удаляемого участника (`Cancelled`).
  - `pos`: сохраняет координаты на канвасе.
  - `wire` / `unwire` непустые → `400 Bad Request` (`"crew mode has no DAG edges"`).
- **`POST /api/runs/:id/update-node`** (`src/ui/control.rs:454`) — в режиме `RunKind::Crew`:
  - Разрешён для любого участника с `!node.status.is_active()` (`Pending | Done | Stopped | Failed`), не только `Pending` (`src/runner/graph.rs:140-163`)!
  - Позволяет менять `role`, `read_only`, `harness`, `model`, `in`, `out`, `cwd`, `workspace`, `permission_mode`, `skills`, `args`, `env`, `timeout_secs`, `watchdog`. `id` неизменен.
  - Если изменились `harness` или `model`, сервер сбрасывает `node.session = None` и пересчитывает `node.resumable` (следующий запуск начнётся в новой сессии с историей последних K запусков).
  - Сохраняет `<run>/flow.yml` атомарно.
  - Если участник активен → `409 Conflict`.

#### 4.2.3 Сообщения Team Chat и межагентные вызовы

- **`POST /api/runs/:id/crew/messages`** (только оператор) — отправить пользовательское сообщение одному или нескольким участникам:
  - **Запрос:**
    ```json
    {
      "to": ["architect", "dev"],
      "body": "Оцените, как лучше добавить rate limiting в API.",
      "reply_to": "msg-12",
      "new_session": false
    }
    ```
    - `to`: обязательный непустой массив уникальных `member_id` (дедуплицируется сервером). Если пуст или содержит неизвестного участника → `400 Bad Request`.
    - `body`: непустой текст ≤ 16 384 байт (`400` если пуст/слишком длинный).
    - `reply_to`: опциональный `msg_id` для связывания контекста (и если `reply_to` указывает на сообщение в незавершённой цепочке, опционально продолжает контекст, создавая новый `chain_id` с полным бюджетом автономных ходов — пользовательский ход всегда получает свежий бюджет!).
    - `new_session`: опциональный `bool` (по умолчанию `false`); если `true`, перед запуском сбрасывает `session` у адресатов (без удаления истории).
  - **Поведение:** создаёт `CrewChain` (`chain-<seq>`), записывает `CrewMessage` (`kind: "user"`, `author: "user"`, `to`), для каждого адресата из `to[]` создаёт `CrewInvocation` (`trigger: "user"`, `hop_index: 0`) и ставит в его FIFO-очередь; будит планировщик (независимые адресаты стартуют параллельно!).
  - **Ответ `201 Created`:**
    ```json
    {
      "message": { "...CrewMessage..." },
      "chain": { "...CrewChain..." },
      "invocations": [ { "...CrewInvocation..." } ]
    }
    ```
  - **Ошибки:** `400` (не Crew-run, пустой `to`/`body`, неизвестный участник, некорректный `reply_to`), `409` (очередь участника переполнена > `max_queue_per_member`).

- **`POST /api/runs/:id/crew/say`** (только scoped агент с `AgentScope::Crew`) — структурированное обращение агента к коллеге или публикация краткого ответа:
  - **Запрос:**
    ```json
    {
      "to": ["dev"],
      "kind": "ask",
      "body": "Проверь, какие эндпоинты в src/ui/control.rs уже используют AgentClaims.",
      "artifacts": ["art-7"],
      "files": ["/abs/or/rel/path/to/note.md"]
    }
    ```
    - `kind`: `"ask" | "handoff" | "reply" | "result"`.
      - `"ask"`: `to` — 1..N коллег (не `self`, не `"user"`). Проверяет бюджет `chain`, `max_ask_depth`, отсутствие цикла в графе ожиданий `ask_waits`! Создаёт `CrewMessage(kind="ask")`, для каждого адресата создаёт `CrewInvocation(trigger="ask")` + `AskWait`. Если `auto_paused == true`, запускаемые `CrewInvocation` помечаются `paused_by_gate: true`.
      - `"handoff"`: `to` — 1..N коллег (не `self`, не `"user"`). Проверяет бюджет `chain`. Создаёт `CrewMessage(kind="handoff")` и `CrewInvocation(trigger="handoff")`. Если текущий запуск сам имеет `fulfills_ask_id` и `to.len() == 1`, право ответа на `AskWait` передаётся адресату (при `to.len() > 1` `handoff` не может расщепить один `AskWait` → `400 Bad Request`).
      - `"reply"` / `"result"`: `to` опускается или `["user"]` (для `reply` адресат подставляется из `fulfills_ask_id`). Записывает явное краткое итоговое сообщение для текущего запуска (и при завершении запуска сервер не дублирует его авто-сообщением из stdout!).
    - `artifacts`: опциональные `artifact_id` (уже существующие в этом run — например, ранее опубликованные или полученные на вход).
    - `files`: опциональные пути файлов, которые CLI `zori crew say --artifact <file>` предварительно загружает через `/crew/publish` (или передаёт multipart/JSON — **проще и безопаснее: CLI сначала вызывает `POST /api/runs/:id/crew/publish` для каждого `--artifact <file>`, получает `artifact_id`, и передаёт их в `artifacts[]`!** Так серверу вообще не нужно читать произвольные пути из JSON-тела `say`, и модель безопасности прозрачна!).
  - **Автоматическая передача артефактов отправителя:** если `artifacts` не указан, или в дополнение к явно указанным, сервер автоматически включает в `input_artifacts` запуска адресата **все артефакты текущего `invocation_id` отправителя** (включая опубликованные через `publish` ранее в этом ходе, плюс `output.md` и `changes.diff` — они допривязываются к сообщению/артефактам при завершении хода отправителя, если адресат стартует после завершения или может прочитать их через `zori crew artifact`). Чтобы адресат ГАРАНТИРОВАННО видел `output.md` и `changes.diff` отправителя, планировщик ставит на `CrewInvocation` поле `wait_for_parent_finish: bool = true` (для `ask` и `handoff`): адресат получает статус `Queued` сразу, а стартует как только текущий ход отправителя завершился и зафиксировал `output.md` + `changes.diff`! Это также полностью устраняет гонку по общему `cwd` между отправителем и адресатом!
  - **Ответ `201 Created`:**
    ```json
    {
      "message": { "...CrewMessage..." },
      "invocations": [ { "...CrewInvocation..." } ],
      "ask_waits": [ { "...AskWait..." } ],
      "paused": false,
      "chain_hops_used": 2,
      "chain_hops_limit": 12
    }
    ```
  - **Ошибки:**
    - `400` (`self_target`, `unknown_member`, `empty_body`, `invalid_kind`, `multi_handoff_under_ask`)
    - `403` (вызвано не агентом / нет `AgentScope::Crew` / запуск не активен)
    - `409` (`cycle_detected`, `budget_exhausted`, `ask_depth_exceeded`, `chain_stopped`, `queue_full`)

- **`POST /api/runs/:id/crew/publish`** (только scoped агент с `AgentScope::Crew`) — опубликовать файл-артефакт:
  - **Запрос** (JSON с содержимым или сырой байтовый поток; для совместимости с `ureq` в `src/cli_runtime.rs` — JSON с base64 для бинарных / UTF-8 текстом, лимит 10 MiB; либо raw body + query `?name=report.md&kind=document&description=...`):
    Выбираем **raw binary body + query-параметры** (`Content-Type: application/octet-stream`), чтобы не тратить +33% на base64 и работать потоково:
    `POST /api/runs/:id/crew/publish?name=<safe_name>&kind=<document|log|diff|file>&description=<opt>`
    - Валидация `name`: только одно имя файла (без `/`, `\`, `..`, `\0`, длина 1..128), при коллизии в `published/` добавляется суффикс `-2`, `-3`.
    - Максимальный размер одного файла: **10 MiB** (`413 Payload Too Large`).
    - Сервер вычисляет `sha256`, определяет MIME (`artifact_content_type` + `.md` → `text/markdown; charset=utf-8`, `.diff`/`.patch` → `text/x-diff; charset=utf-8`), пишет атомарно в `tasks/<member>/<nonce>/published/<name>`, регистрирует `CrewArtifact` в `CrewState.artifacts` и добавляет `artifact_id` в `invocation.artifacts`.
  - **Ответ `201 Created`:** `{ "artifact": { "...CrewArtifact..." } }`

#### 4.2.4 Чтение состояния, истории и артефактов (оператор и scoped агент)

- **`GET /api/runs/:id/crew/state`** — компактная сводка состояния Crew (без полной истории сообщений):
  ```json
  {
    "run_id": "backend-squad-1797874565000",
    "version": 42,
    "auto_paused": false,
    "config": { "max_parallel": 2, "max_autonomous_hops": 12, "max_ask_depth": 6, "max_queue_per_member": 32, "history_window": 5, "skill": true },
    "members": [
      {
        "id": "architect",
        "role": "System design, API contracts",
        "harness": "codex",
        "model": "gpt-5.4",
        "permission_mode": "plan",
        "read_only": true,
        "status": "done",
        "resumable": true,
        "has_session": true,
        "active_invocation": null,
        "queue_len": 0,
        "waiting_replies": 0
      }
    ],
    "chains": { "chain-1": { "...CrewChain..." } },
    "queues": { "dev": ["inv-5"] },
    "ask_waits": [ { "...AskWait..." } ],
    "messages_count": 14,
    "invocations_count": 9,
    "artifacts_count": 11
  }
  ```
- **`GET /api/runs/:id/crew/messages?after_seq=<u64>&limit=<usize>&chain_id=<opt>&member=<opt>`**
  - Возвращает сообщения с `seq > after_seq` (по умолчанию `after_seq=0`, `limit=200`, макс `500`), в порядке возрастания `seq`:
    ```json
    {
      "version": 42,
      "messages": [ { "...CrewMessage..." } ],
      "artifacts": { "art-1": { "...CrewArtifact..." } },
      "has_more": false,
      "next_after_seq": 14
    }
    ```
    *(Карта `artifacts` содержит метаданные только тех артефактов, на которые ссылаются возвращённые сообщения — фронт получает имена/размеры/типы за один запрос!)*
- **`GET /api/runs/:id/crew/invocations?after_seq=<u64>&limit=<usize>&member=<opt>&chain_id=<opt>`**
  - Возвращает `{ "version": 42, "invocations": [...], "has_more": false, "next_after_seq": 9 }`.
- **`GET /api/runs/:id/crew/artifacts?member=<opt>&invocation=<opt>&chain_id=<opt>`**
  - Возвращает `{ "artifacts": [ { "...CrewArtifact..." } ] }` (от новых к старым).
- **`GET /api/runs/:id/crew/artifacts/:artifact_id?download=1`**
  - Потоково отдаёт содержимое любого Crew-артефакта (`output.md`, `changes.diff`, `published/*`) напрямую по `artifact_id` (минуя 9-файловый whitelist `artifact_file_kind` в `src/ui/runs.rs:462-471`, но со строгими проверками `O_NOFOLLOW`, `canonicalize` + `starts_with(run_dir)`). Дополнительно расширяем `artifact_file_kind` (`src/ui/runs.rs:462-471`) именами `"output.md"` и `"changes.diff"`, чтобы существующий эндпоинт файлов ноды и `NodePanel` (desktop + phone) могли единообразно открывать их превью. При `?download=1` добавляет `Content-Disposition: attachment; filename="..."`; без него — `inline` с безопасным `Content-Type` и `X-Content-Type-Options: nosniff` (уже ставится в `boundary_guard`, `src/ui/guard.rs:169`).
- **`GET /api/runs/:id/nodes/:node/details?attempt=<nonce>&invocation=<inv_id>&turns=...`** (расширение существующего `src/ui/runs.rs:778`)
  - Если `attempt` или `invocation` НЕ заданы — 100% прежнее поведение для Pipeline и общего вида ноды.
  - Если задан `attempt=<nonce>` (или `invocation=<inv_id>`, который резолвится в `(member, attempt_nonce)`):
    - Ищет `AttemptSpan` с таким `nonce`.
    - Возвращает срез `turns[turn_start..turn_end]`, `thoughts[thought_start..thought_end]`, `tool_calls[tool_start..tool_end]` (через `DetailChannels::ALL`, без потери `tool_calls` и `thoughts`!).
    - Читает `output` из `tasks/<node>/<nonce>/out.txt`, `stderr` из `err.txt`, `prompt` из `prompt.txt`, наличие `changes.diff` (для вкладок Output / Brief / Changes / Transcript).
    - Дополнительно возвращает в JSON: `"attempt": "<nonce>"`, `"invocation": { ... }` (если Crew), `"thoughts": [...]`, `"tool_calls": [...]`, `"prompt": "..."`, `"artifacts": [...]`.

#### 4.2.5 Управление выполнением (только оператор)

- **`POST /api/runs/:id/crew/pause`**
  - Запрос: `{ "paused": true }` (или `false`).
  - При `false` немедленно будит планировщик и запускает все удержанные `paused_by_gate` запуски (учитывая FIFO, `cwd`-блокировку и `max_parallel`).
  - Ответ `200 OK`: `{ "auto_paused": true, "resumed_invocations": 0, "version": 43 }`.
- **`POST /api/runs/:id/crew/invocations/:inv_id/stop`**
  - Останавливает конкретный запуск (`Running`/`WaitingOperator` → `stop_node(member)`; `Queued` → сразу `Cancelled` и удаление из очереди; `WaitingReply` → отменяет дочерние `AskWait` этого запуска и переводит в `Stopped`).
  - Ответ `200 OK`: `{ "invocation": { "...CrewInvocation..." } }`.
  - Ошибки: `404` (нет запуска), `409` (запуск уже терминальный).
- **`POST /api/runs/:id/crew/chains/:chain_id/stop`**
  - Останавливает всю цепочку от исходного запроса пользователя: помечает `chain.status = Stopped`, отменяет все `Queued` запуски цепочки, вызывает `stop_node` для всех активных запусков цепочки, отменяет все `AskWait` цепочки, добавляет `CrewMessage(kind="system", body="Цепочка остановлена оператором.")`.
  - Ответ `200 OK`: `{ "chain": { "...CrewChain..." }, "stopped_invocations": ["inv-3", "inv-4"] }`.
- **`POST /api/runs/:id/crew/members/:member/reset-session`**
  - Явная «новая сессия» для участника: очищает `node.session = None` (не удаляя участника, его историю, транскрипты и артефакты!). Если участник активен → `409 Conflict`.
  - Ответ `200 OK`: `{ "member": "architect", "session_cleared": true }`.

### 4.3 SSE / `ui-events` контракт (`src/state.rs:3991-4012`)

Существующий маршрут `GET /api/runs/:id/ui-events` (`event: run`) расширяется **обратно-совместимо**:
- Верхнеуровневые поля `compact_state_json` получают:
  - `"kind": "pipeline" | "chat" | "crew"` (рядом с сохраняемым `"is_chat"`).
  - `"crew": null` (опускается для Pipeline/Chat) либо компактный объект для `RunKind::Crew`:
    ```json
    "crew": {
      "version": 42,
      "auto_paused": false,
      "messages_count": 14,
      "last_message_seq": 14,
      "invocations_count": 9,
      "last_invocation_seq": 9,
      "artifacts_count": 11,
      "queues": { "dev": ["inv-5"] },
      "active_invocations": {
        "architect": { "id": "inv-4", "chain_id": "chain-2", "trigger": "user", "status": "running", "attempt_nonce": "t1797874600" }
      },
      "waiting_replies": {
        "dev": 1
      },
      "active_chains": [
        { "id": "chain-2", "root_message": "msg-10", "hops_used": 2, "hops_limit": 12, "status": "active" }
      ]
    }
    ```
- В `compact_node_json` (`src/state.rs:3878-3985`) добавляются **новые** опциональные поля:
  - `"role": node.role` (прокидывается без отдельного запроса `/flow`);
  - `"has_session": node.session.is_some()`;
  - `"resumable": bool` (**новое поле** в контракте — сейчас в `compact_node_json` его нет! Заполняется backend из `node.resumable` — т.е. `!conn.transcript_chat && conn.steerable()` — и согласуется с `GET /crew/state` `members[].resumable`, чтобы `crew-ui` отображал бейдж `stateless (rolling context)` без угадывания).
- В `SemanticSignature` (`src/state.rs:4048-4084`) включается `crew.version`, чтобы изменения сообщений/запусков/паузы публиковались в `ui-events` **немедленно** (`StateChange.urgent = true`, `src/state.rs:1453`, в обход 250ms-окна `compact_pump` `src/state.rs:4125, 4132-4140`). Чтобы избежать urgent-шторма при fan-out (например, `@a @b @c` или множественный `--ask`), планировщик и обработчики `POST /crew/messages`/`say` выполняют весь пакет мутаций в рамках одного захвата состояния с **одним** инкрементом `crew.version` (1 urgent-фрейм вместо N+1), а клиент в `web/store.js` коалесирует параллельные запросы `?after_seq=` (не более 1 in-flight запроса на тип курсора).
- **Протокол клиента (`web/store.js`):** когда в `run`-фрейме `snap.crew.last_message_seq > S.crewCursor.msgSeq` (или сменился `snap.instance`), клиент делает один инкрементальный запрос `GET /api/runs/:id/crew/messages?after_seq=<msgSeq>` (и аналогично для `invocations` при росте `last_invocation_seq`). Никакого polling, строго O(1) размер каждого SSE-фрейма, 100% восстановление после реконнекта!

### 4.4 CLI `zori crew ...` (`src/main.rs`, `src/cli_runtime.rs`)

Новая подкоманда `Crew { #[command(flatten)] conn: ConnArgs, #[command(subcommand)] action: CrewCommand }` в `src/main.rs:135`. Все подкоманды поддерживают глобальные `--endpoint`, `--token`, `--runs-root`, `--json` и автоподстановку `--run` из `ZORI_RUN_ID`.

| Команда | Назначение | Кто вызывает | HTTP / Offline |
|---|---|---|---|
| `zori crew say --to <name> [--to <name2>] (--ask \| --handoff) [--artifact <file> ...] "<text>"` | Обратиться к коллеге (или нескольким): консультация (`--ask`) или передача задачи (`--handoff`). Файлы `--artifact` сначала публикуются через `/crew/publish`, затем отправляется `/crew/say`. | Агент (scoped token) | `POST /crew/publish` (0..N) → `POST /crew/say` |
| `zori crew say --reply [--artifact <file> ...] "<short text>"` | Опубликовать явный краткий ответ в Team Chat для текущего запуска (вместо авто-резюме из stdout). `--result` — синоним `--reply`. | Агент (scoped token) | `POST /crew/publish` (0..N) → `POST /crew/say` (`kind: "reply"\|"result"`) |
| `zori crew publish <file> [--name <alias>] [--kind document\|log\|diff\|file] [--description "<desc>"]` | Опубликовать файл как артефакт текущего запуска; печатает `artifact_id` и метаданные. | Агент (scoped token) | `POST /crew/publish` |
| `zori crew members [--run <id>]` | Список участников команды с `@name`, ролью, harness/model, статусом, длиной очереди. | Агент и оператор | `GET /crew/state` (offline fallback из `state.json` + `flow.yml`) |
| `zori crew history [--limit N] [--member <name>] [--chain <id>] [--after-seq N] [--run <id>]` | Прочитать историю сообщений Team Chat (по умолчанию последние 20 сообщений, с id артефактов и запусков). | Агент и оператор | `GET /crew/messages` (offline fallback из `state.json`) |
| `zori crew artifact <artifact_id> [--out <path>] [--run <id>]` | Прочитать (stdout) или сохранить (`--out`) содержимое артефакта по id. `zori crew artifacts [--member <name>] [--invocation <id>]` — список артефактов. | Агент и оператор | `GET /crew/artifacts[/:id]` (offline fallback с диска) |
| `zori crew send --to <name> [--to <name2>] [--reply-to <msg_id>] [--new-session] "<text>" --run <id>` | Отправить сообщение от лица оператора из терминала. | Оператор | `POST /crew/messages` |
| `zori crew pause / resume --run <id>` | Поставить на паузу / возобновить автокоммуникацию. | Оператор | `POST /crew/pause` |
| `zori crew stop (--invocation <inv_id> \| --chain <chain_id>) --run <id>` | Остановить запуск или всю цепочку. | Оператор | `POST /crew/{invocations,chains}/.../stop` |

**Коды выхода CLI:** `0` — успех; `1` — ошибка валидации/авторизации/сети/цикла/бюджета (понятное сообщение на stderr, при `--json` структурированный JSON с `error` и `code`).

### 4.5 Формат промпта и `# Zori crew context`

#### А. Первая сессия / «Новая сессия» / harness без native resume (`src/crew/context.rs`, расширение `src/team.rs`)

Сборка в строгом порядке (максимально близко к `render_prompt`, `src/runner/prompt.rs:23-97`):
1. **Постоянные инструкции участника** (`task.in_text()`, если не пусты).
2. **`# Zori crew context`** (динамический блок):
   - Идентичность: `You are @<id> (<role>)`, harness/model, `workspace`/`cwd`, режим (`read-only` или `read-write`), `session: fresh`.
   - Состав команды: таблица/список всех остальных участников (`@<id> — <role> [<harness>/<model>, <status>, queue=<n>]`).
   - Текущее обращение (`## Current request`):
     - `From: user | @<sender>`
     - `Kind: user | ask | handoff | ask-resume`
     - `Chain: <chain_id> (autonomous hops used: <used>/<limit>)`
     - `Reply-to: <msg_id>` (если есть)
     - Компактная цепочка связанных сообщений текущей `chain_id` (до 6 предшествующих сообщений этой цепочки, каждое обрезано до 600 символов; не вся история чата!).
     - Текст текущего обращения (или блок ответов всех адресатов при `ask-resume`).
   - Переданные артефакты (`## Available artifacts`): список `artifact_id`, имя, размер, описание, откуда пришёл, и команда чтения `zori crew artifact <id>`.
3. **`# Recent own history`** (только если у участника уже были прошлые запуски в этой команде, при новой сессии или без resume):
   - Сводки последних `K` (по умолчанию `5`, общий лимит блока ≤ **6 KiB**) собственных завершённых запусков: `[<inv_id>, <time>, from <initiator>, status=<st>] <краткий итог ≤ 400 символов> (artifacts: art-3, art-4)`.
   - Подсказка: для более глубокого контекста используй `zori crew history` и `zori crew artifact <id>`.
4. **`# Skill: zori-crew`** + пользовательские скиллы участника (`# Skill: <name>`).
5. **`# Output`** (если задано `task.out`).
6. **`# Operator communication protocol`** (`ASK:`/`ASK_INLINE:` из `src/watchdog.rs:339-364`, если включён watchdog).

#### Б. Повторное обращение на native resume (`ExecMode::Resume`)

На resume в сессию отправляется **только компактная дельта** (инструкции, `zori-crew` и протокол уже есть в истории сессии):
```markdown
# Incoming crew message
From: @architect (kind: ask, chain: chain-4, hops: 1/12, msg: msg-18)
Working directory: /srv/dev/my-project

Проверь, какие маршруты в src/ui/control.rs уже проверяют AgentClaims, и приложи список.

## Team updates (если состав/роли изменились с прошлого твоего запуска)
- + @qa (QA & Playwright E2E)

## Attached artifacts
- `art-11` (`output.md`, 4.2 KiB, from @architect) — read via `zori crew artifact art-11`
- `art-12` (`design-notes.md`, 1.8 KiB, from @architect) — read via `zori crew artifact art-12`
```
При `ask-resume` (возврат ответа на консультацию):
```markdown
# Crew replies to your consultation (chain: chain-4, hops: 2/12)

## Reply from @dev (msg: msg-19, status: done)
Проверил src/ui/control.rs: AgentClaims используются в spawn_node, submit_verdict и send_message.
Artifacts:
- `art-13` (`claims-audit.md`, 2.1 KiB) — read via `zori crew artifact art-13`

Continue your task using the received reply and artifacts.
```

---

## 5. Встроенный скилл `zori-crew` и поведение для harness без resume

### 5.1 Подключение (provider-agnostic)

1. Файл `skills/zori-crew.md` компилируется в бинарь по образцу `BUILTIN_TEAM` (`src/skills.rs:77`) как `pub const BUILTIN_CREW: &str = include_str!("../skills/zori-crew.md");`, добавляется в `BUILTINS` (`src/skills.rs:80-88`) и `builtin_skill()` (`src/skills.rs:287-321`).
2. **Автоподключение — отдельным Crew-хуком, не через `skills::effective` и не через `team_context`:**
   - `skills::effective(flow, task)` (`src/skills.rs:125-133`) выполняет только дедуп-конкатенацию `flow.skills + task.skills` и не содержит автодобавлений; его контракт остаётся чистым.
   - Флаг `team_context` (`src/config.rs:65, 316`, гейт `src/team.rs:113-129`, инъекция `src/runner/run.rs:596-631`) управляет блоком `TeamContext`, а не загрузкой скиллов.
   - По существующему прецеденту `orchestration::attach_orchestration_skill` (`src/runner/orchestration.rs:451-461`, где на `:460` выполняется `task.skills.push("zori-team")`), вводим отдельный хук `crew::attach_crew_skill(&flow, &mut task)`: при `flow.mode == FlowMode::Crew` и `flow.crew.as_ref().and_then(|c| c.skill).unwrap_or(true)` добавляет `"zori-crew"` в `task.skills` (если ещё не присутствует). Отключение выполняется отдельным флагом `crew.skill: false` (§3.1).
3. Благодаря стандартному `Resolver::for_flow` (`src/skills.rs:147-161`, где built-ins просматриваются последними), пользователь может переопределить встроенный `zori-crew` собственным `zori-skills/zori-crew.md` или `~/.zori/skills/zori-crew.md` (D10) — работает одинаково на всех провайдерах/моделях (`codex`, `claude`, `opencode`, `devin`, `agy`, `coddy`, `pi`, `qwen`, custom).

### 5.2 Полный текст черновика `skills/zori-crew.md`

```markdown
---
description: Teamwork discipline and Zori Crew runtime CLI for persistent multi-agent teams
---

You are a persistent member of a Zori Crew — a standing team of specialist agents collaborating in a shared Team Chat. Your prompt includes a `# Zori crew context` block (on fresh sessions) or `# Incoming crew message` delta (on resumed sessions) telling you who you are, who your teammates are, who initiated the request, and what artifacts are attached.

## Communication culture
- **Be concise in Team Chat.** Your chat message should be a crisp summary (key answer, decision, status, next action — typically 2–8 lines). Never paste huge logs, diffs, or full specifications into the chat message.
- **Put details in artifacts.** Write detailed reports, designs, reviews, test logs, and plans to files and publish them with `zori crew publish <file>` (or pass `--artifact <file>` to `zori crew say`). Your full stdout is also automatically saved as `output.md`, and workspace Git changes (if any) are captured as `changes.diff`.
- **Do not duplicate work.** Respect each teammate's role and competencies. If a colleague already owns an area or produced an artifact, read their artifact (`zori crew artifact <id>`) instead of redoing it.
- **Ask specific, actionable questions.** When addressing a colleague, state the exact question or deliverable, why you need it, and attach relevant artifacts.
- **Involve only the right specialists.** Call a colleague only when their expertise genuinely helps. Avoid unnecessary round-trips, meta-discussion, or "thanks / acknowledged" replies.
- **Finish cleanly without extra hops.** Once the user's request (or the colleague's question) is answered, finish your turn directly without calling anyone else.

## Structured routing via Zori Crew CLI
Zori injects `ZORI_RUN_ID`, `ZORI_NODE_ID`, `ZORI_INVOCATION_ID`, `ZORI_ENDPOINT`, and a scoped `ZORI_TOKEN`. Plain text `@mentions` in your prose or code **never** trigger colleagues — all routing is explicit via CLI (all commands support `--json`):

- `zori crew members` — inspect the current team roster, roles, statuses, and queues.
- `zori crew history [--limit 20] [--chain <id>]` — inspect recent Team Chat messages if you need context beyond what was passed to you.
- `zori crew artifacts [--member <name>]` — list artifacts produced in this Crew.
- `zori crew artifact <artifact_id> [--out <file>]` — read an artifact produced by a teammate or your earlier run.
- `zori crew publish <file> [--description "<desc>"]` — publish a file (report, plan, log, doc) as a Crew artifact attached to your current run.
- **Consult a colleague and continue your work afterwards (`--ask`):**
  `zori crew say --to <member> --ask [--artifact <file>] "<specific question>"`
  You may ask multiple colleagues in one turn. **Never wait or poll for their reply!** Finish your turn immediately after sending your `--ask`; Zori will automatically resume your session with their reply and artifacts as soon as they finish.
- **Hand off a task completely (`--handoff`):**
  `zori crew say --to <member> --handoff [--artifact <file>] "<clear assignment>"`
  Use `--handoff` when another specialist should take over and finish the work; then end your turn cleanly.
- **Publish an explicit short summary for Team Chat (`--reply`):**
  `zori crew say --reply [--artifact <file>] "<concise chat summary>"`
  Optional: use this when your stdout is long and you want a curated short message in Team Chat while your full output stays in `output.md`.

## Rules and guardrails
- **Never wait behind yourself.** After `zori crew say --ask` or `--handoff`, finish your turn promptly — your colleague's run starts after your turn settles so they receive your complete `output.md`, `changes.diff`, and published artifacts without workspace conflicts.
- **Respect cycles and budgets.** If `zori crew say` fails with a cycle or hop-budget error, do not retry in a loop — conclude with what you know or ask the human operator using `ASK:`.
- **Workspace hygiene.** If you are in read-only mode, do not attempt to modify project files. If you modify files in the shared working directory, keep changes clean and minimal; Zori captures your exact diff as `changes.diff`.
```

### 5.3 Поведение для harness без нативного resume

1. **Матрица поддержки resume (по `src/connectors.rs:195-198, 1376, 1608-1611, 1744-1752`, `src/state.rs:167-207` и `src/runner/exec.rs:98-113`):**
   - **Нативный resume:** встроенные агентские harness `coddy`, `codex`, `claude`, `pi`, `qwen`, `agy`, `opencode` (ACP `session/load`), `devin` (ACP `session/load`), а также `echo` (синтетический steering). Всего встроенных id **10** (включая `prompt`, `src/connectors.rs:195-198`).
   - **Без нативного resume (stateless / rolling-окно Crew):**
     - пользовательские CLI из `~/.zori/harnesses.yml` с `SessionRef::Opaque` (в нативном resume отклоняются ошибкой «cannot be steered», `src/connectors.rs:1611`, гейт `steerable()` `src/connectors.rs:1744-1752`);
     - пользовательские текстовые harness с `conn.transcript_chat == true` (`src/config.rs:524-525`, поле коннектора `src/connectors.rs:30`), которые порождают `SessionRef::Transcript { attempt }` (`src/connectors.rs:1608`): в Pipeline они продолжаются через Transcript-replay (`src/runner/run.rs:3126-3160`, конкатенация `prompt.txt + out.txt` на `:3147` без ограничения размера), но в долгоживущем Crew вместо безразмерного Transcript-replay используется ограниченное скользящее окно последних `K` запусков;
     - ACP-серверы без `loadSession` или с протухшей сессией (`src/runner/acp_exec.rs:1043-1121`).
2. **Политика Crew при запуске участника:**
   - Перед запуском планировщик проверяет:
     ```rust
     let can_native_resume = !inv.fresh_session
         && !conn.transcript_chat
         && resumable(&node.session)
         && !matches!(
             node.session,
             Some(SessionRef::Opaque { .. } | SessionRef::Transcript { .. })
         );
     ```
   - Если `can_native_resume == true`: запускается `ExecMode::Resume(session, delta_prompt)`.
     - **Восстановление при отказе resume:** если сам вызов resume падает с ошибкой сессии (например, сессия удалена провайдером, или ACP `session/load` не удался / `loadSession` не поддерживается — `src/runner/acp_exec.rs:1043-1121` эмитит `RunEvent::Notice` на `:1045-1050` / `:1075-1081` и пересоздаёт сессию через `new_session` на `:1089-1093`, по которому `ExecutionCore` выставляет `session_recreated = true`), планировщик делает **ровно 1** автоматический fallback-перезапуск в режиме `fresh_session = true` с полным контекстом (`# Zori crew context` + `# Recent own history` + `zori-crew`) и системной заметкой в транскрипте `[crew] session expired, restarted with crew context`.
   - Если `can_native_resume == false` (stateless / `conn.transcript_chat` / `SessionRef::Opaque`, первая сессия или оператор нажал «Новая сессия»):
     - Запускается `ExecMode::FirstRun` с `ResetPolicy::CrewKeepHistory` (история и прошлые попытки участника НЕ стираются!), в промпт подаётся полный пакет: постоянные инструкции + `# Zori crew context` + `# Recent own history (last K=5)` + `# Skill: zori-crew` + протокол `ASK:`.
   - В UI на карточке и в `Settings` участника с `resumable === false` (новое поле `compact_node_json` / `GET /crew/state`, §4.3) показывается честный бейдж `stateless (rolling context)`, а кнопка «Новая сессия» неактивна/скрыта.

---

## 6. Семантика планировщика Crew (`src/crew/scheduler.rs`)

### 6.1 Архитектура планировщика и цикл жизни запуска

Каждый `ManagedRun` с `kind == RunKind::Crew` при создании или перезагрузке (`load_run`) получает `CrewCoordinator` (`Arc<CrewCoordinator>`), хранящий:
- Ссылку на `Emitter`, `TrackedRun` (использует его `art: RunArtifacts`, `stop_nodes`, `answers`, `control`, `overrides`, `topology`).
- **Собственный ограниченный `permits: Arc<Semaphore>`** (или `TrackedRun.permits`, сконструированный строго через crew-дефолт при создании Crew run): Crew **не** наследует семантику Pipeline `flow.max_parallel == None → Semaphore::MAX_PERMITS` (неограниченно, `src/runner/run.rs:368-379, 383`, `src/config.rs:34-35`), а использует явный лимит `crew.max_parallel.or(flow.max_parallel).unwrap_or(2).clamp(1, Semaphore::MAX_PERMITS)`.
- `cwd_locks: Arc<StdMutex<HashMap<PathBuf, Arc<tokio::sync::RwLock<()>>>>>` — per-cwd RW-блокировки.
- `wakeup: Arc<tokio::sync::Notify>` — сигнал пересчёта расписания.
- Фоновый цикл диспетчера (регистрируется через `state.spawn_driver` для корректного graceful shutdown, `src/ui/state.rs:107-115`), просыпающийся по `wakeup`, завершению любого запуска или `shutdown`.

**Ни один процесс harness не живёт постоянно:** между запусками участник — это лишь запись в `RunState.nodes` и `CrewState`, потребляющая 0 процессов.

### 6.2 Очереди, параллелизм и порядок блокировок

1. **FIFO на участника и ≤ 1 активный запуск на участника:**
   - У каждого участника `m` есть очередь `crew.queues[m]: Vec<String>` (список `invocation_id`).
   - В один момент у участника может быть не более **1** запуска в статусе `Running | WaitingOperator`. (Запуск в `WaitingReply` **не** держит слот `max_parallel` и **не** держит `cwd` lock — процесс участника уже завершён и `TaskStatus = Done`, см. также обработку `WaitingReply` при удалении участника в §4.2.2.)
     - **Решение для MVP:** пока у Alice есть активный `WaitingReply`, её очередь удерживает сторонние запуски за ним (кроме собственного `AskResume`, который встаёт в голову очереди Alice как только `AskWait` разрешился!). Это предотвращает смешивание несвязанного диалога посередине незаконченной консультации. При этом если A спросила B, а B спросит C, сама B в `WaitingReply`, A в `WaitingReply`, а C спокойно работает! И если A спросила B, а B попыталась спросить A — это ловит цикл-детектор и немедленно отклоняет с `409 cycle_detected`!
2. **Параллелизм независимых агентов и семафор `max_parallel`:**
   - В Pipeline `flow.max_parallel: Option<usize>` (`src/config.rs:34-35`) при `None` разворачивается в `Semaphore::MAX_PERMITS` (`src/runner/run.rs:368-379`, конструирование `:383`, захват `:2559-2563`), что при fan-out `ask`/`--handoff` в Crew привело бы к неограниченной лавине процессов и расходу токенов.
   - Поэтому Crew задаёт собственный явный лимит `CrewConfig.max_parallel: Option<usize>` с дефолтом **`DEFAULT_CREW_MAX_PARALLEL = 2`**: эффективный лимит `crew.max_parallel.or(flow.max_parallel).unwrap_or(2).clamp(1, Semaphore::MAX_PERMITS)` (значение дефолта `2` вынесено на подтверждение оператору в §11.2).
   - Независимые участники (например, при упоминании `@architect @dev` или двух параллельных `--ask`) диспетчируются одновременно и работают параллельно в пределах этого семафора.
3. **Конфликты рабочей директории (`cwd`) в MVP:**
   - Для каждого запуска определяется канонический `cwd`:
     - `workspace: Some(Workspace::Task)` → `<run>/tasks/<member>/work` (уникален на участника, никогда не конфликтует).
     - `workspace: None | Some(Workspace::Flow)` (дефолт в Crew!) → канонический `task.cwd.or(flow.cwd).unwrap_or(process_cwd)`.
   - Классификация доступа (read-only vs read-write):
     - Опора только на `effective_permission_mode(&flow, &task)` (`src/runner/env.rs:58-72`, возвращает `Option<PermissionMode>`, где `None` исторически трактуется коллерами как `Bypass`, напр. `src/runner/orchestration.rs:694`) недостоверна, так как у `pi`, `echo` и `prompt` поле `permission_modes` пусто (`vec![]`, `src/connectors.rs:70, 484-485`), и они иначе всегда считались бы writer-ами с ложными write-локами и пустыми снимками `changes.diff`.
     - Поэтому вводится явный флаг `Task.read_only: bool` (§3.1) и правило:
       `is_read_only = task.read_only || (!conn.permission_modes.is_empty() && effective_permission_mode(&flow, &task) == Some(PermissionMode::Plan))`.
     - **ReadOnly (`is_read_only == true`)** → берёт `cwd_lock.read_owned().await` и пропускает захват `changes.diff`.
     - **ReadWrite (`is_read_only == false`)** → берёт `cwd_lock.write_owned().await` и выполняет захват `changes.diff`.
   - **Строгий порядок захвата (защита от deadlock и голодания):**
     1. Проверка и резервирование слота участника (под `admission` lock).
     2. Ожидание `wait_for_parent_finish` (если запуск порождён `ask`/`handoff`, ждёт завершения хода родителя — обычно уже завершён или заканчивается через секунды).
     3. Захват `cwd_lock` (`read` или `write`, в `tokio::select!` с `StopSet`).
     4. Захват `permits` (`max_parallel` semaphore, в `tokio::select!` с `StopSet`).
     *(Сначала `cwd_lock`, потом `permits` — гарантирует, что writer, ждущий другого writer-а в том же `cwd`, не занимает дефицитный слот `max_parallel` и не блокирует агента в другом каталоге!)*
   - **Захват `changes.diff` (для ReadWrite-запусков в Git-репозитории — новая реализация `src/crew/diff.rs`):**
     - **Важно:** это **новая** реализация по образцу temp-index из `Worktree::publish` (`src/runner/worktree.rs:655-679`, комментарий `:643-645`), а **не** переиспользование `worktree::capture`/`capture_contents` (`src/runner/worktree.rs:573-646`, который делает `git add -AN` в реальный `.git/index` на `:619` и непригоден для общего `cwd`).
     - **Ловушка env-скраба:** общий git-хелпер в `src/runner/worktree.rs:931-948` делает `env_remove` для `GIT_DIR`, `GIT_COMMON_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_PREFIX` — операции temp-index через него **не пройдут**. Поэтому `src/crew/diff.rs` использует отдельный спавн `git`, который очищает внешние `GIT_DIR`/`GIT_COMMON_DIR`/`GIT_WORK_TREE`/`GIT_PREFIX` (защита от подмены env) и **явно выставляет** `GIT_INDEX_FILE=<attempt>/pre.index` (и `post.index`).
     - Под тем же `cwd_lock.write` до спавна процесса: снимаем `pre_tree` через временный `GIT_INDEX_FILE=<attempt>/pre.index` (переиспользуя 18 правил исключений из `CAPTURE_GENERATED_RULES`, `src/runner/worktree.rs:19-39`).
     - После завершения процесса (до освобождения `cwd_lock.write`!): снимаем `post_tree` через `post.index`, делаем `git diff --binary <pre_tree> <post_tree>`.
     - Если дифф не пуст — пишем `<attempt>/changes.diff` и `diffstat.json`, регистрируем `CrewArtifact(kind="diff", name="changes.diff")`, привязываем к запуску и его итоговому сообщению. Удаляем `pre.index`/`post.index`. Реальный `.git/index` пользователя не изменяется ни на байт.

### 6.3 Семантика `ask` / `handoff` / `reply` и завершение хода

```
User: "@alice разбери баг"
  └─> inv-1 (alice, trigger=user, hop=0)
        ├─ вызывает `zori crew publish trace.log` -> art-1
        ├─ вызывает `zori crew say --to bob --ask --artifact trace.log "Посмотри auth"`
        │    ├─ создаёт msg-2 (ask), inv-2 (bob, trigger=ask, hop=1, wait_for_parent=true), ask-1
        │    └─ alice завершает ход -> inv-1: status=WaitingReply, сохраняет output.md (art-2)
        ├─ inv-2 (bob) получает art-1 + art-2, стартует (параллельно ничто не держит alice!)
        │    └─ bob завершает ход -> msg-3 (reply, to=[alice], artifacts=[art-3 output.md, art-4 changes.diff])
        │    └─ ask-1 -> Answered -> создаётся inv-3 (alice, trigger=ask-resume, hop=2, input_artifacts=[art-3, art-4])
        └─ inv-3 (alice, ExecMode::Resume) получает ответ bob и завершает задачу
             └─ msg-4 (result, to=[user], artifacts=[art-5 output.md]) -> chain-1: Completed!
```

Точные правила:
1. **Множественный `ask` в одном ходе (fan-out):** если `inv-1` вызвал `--ask` к `@bob` и `@carol`, создаются `ask-1` и `ask-2` с одним `asker_invocation = inv-1`. Барьер `inv-1` срабатывает ровно один раз, когда **все** его `AskWait` перешли в терминальное состояние (`Answered | Failed | Stopped | Cancelled`). В `inv-resume` попадают ответы всех N коллег + их артефакты.
2. **Транзитивный `ask` (A → B → C):** пока `inv-2` (B) ждёт ответа от `inv-3` (C), `inv-2` в статусе `WaitingReply` и ещё НЕ закрывает `ask-1` (A). Когда C отвечает → B возобновляется (`inv-4`, наследует `fulfills_ask_id = Some("ask-1")`) → B завершает ход без новых `ask` → закрывает `ask-1` → возобновляется A!
3. **`handoff` от адресата `ask`:** если B, выполняющий `inv-2` с `fulfills_ask_id = Some("ask-1")`, делает `zori crew say --to carol --handoff "..."`, то `ask-1.target_invocation` перенацеливается на `inv-3` (carol), и `inv-3.fulfills_ask_id = Some("ask-1")`. Ответ carol автоматически закроет `ask-1` и разбудит A!
4. **Авто-публикация финального сообщения:** при завершении хода:
   - Если в этом ходе были отправлены `ask` → `inv.status = WaitingReply`, дополнительное финальное `result`-сообщение не дублируется (`output.md` и `changes.diff` прикрепляются к отправленным `ask`-сообщениям и к `inv.artifacts`).
   - Если в этом ходе был `handoff` → `inv.status = Done`, `output.md`/`changes.diff` прикрепляются к `handoff`-сообщению и к `inv.artifacts`.
   - Иначе (обычный финиш): если агент вызвал `zori crew say --reply "<summary>"`, берём этот текст; иначе берём `stdout` (до 2000 символов с аккуратной обрезкой по границе абзаца + суффикс `"\n\n… (полный вывод в output.md)"`). Публикуем `CrewMessage(kind = Reply если fulfills_ask_id.is_some() иначе Result)` с прикреплёнными `output.md`, `changes.diff` и всеми `published`-артефактами этого запуска.

### 6.4 Цепочки, бюджеты, детект циклов и взаимного ожидания

1. **Бюджет автономных ходов (`max_autonomous_hops`, по умолчанию 12):**
   - Ход пользователя имеет `hop_index = 0` и не тратит автономный бюджет.
   - Каждый агентский `ask`, `handoff` и каждое возобновление `ask-resume` инкрементируют `chain.autonomous_hops_used`.
   - **Инвариант резервирования бюджета для `ask` и fan-out:** поскольку множественный `--ask` на `N` адресатов в рамках одного запуска `inv` порождает `N` целевых запусков и **ровно 1** объединённое возобновление `ask-resume` барьера отправителя (§6.3.1), цепочка отслеживает `reserved_ask_resumes` (число открытых барьеров `asker_invocation`, ещё не завершивших `ask-resume`). При приёме `ask` на `N` адресатов требуется:
     `chain.autonomous_hops_used + chain.reserved_ask_resumes + N + needs_resume_reserve <= chain.autonomous_hops_limit`,
     где `needs_resume_reserve = 1`, если у текущего `inv` ещё не зарезервирован барьер `ask-resume`, и `0` при дополнительном `--ask` из того же `inv` в том же ходе.
     - Когда барьер `inv` срабатывает и создаёт `ask-resume`, `reserved_ask_resumes` уменьшается на `1`, а `autonomous_hops_used` увеличивается на `1` (сумма не растёт, поэтому уже разрешённый `ask` **гарантированно** получает `ask-resume`). При отмене/стопе/удалении `inv` до возобновления его резерв освобождается.
     - Для `handoff` на `N` адресатов проверяется `chain.autonomous_hops_used + chain.reserved_ask_resumes + N <= chain.autonomous_hops_limit`.
   - При нарушении инварианта бюджета:
     - Новый `POST /crew/say` с `ask`/`handoff` отклоняется с `409 Conflict` (`code: "budget_exhausted"`).
     - В Team Chat добавляется системное сообщение (`kind: "system"`): `"Достигнут лимит автономных переходов цепочки (12/12). Оператор может продолжить диалог вручную."`
   *(Инвариант резерва при fan-out вынесен на подтверждение оператору в §11.2.)*
2. **Глубина вложенных `ask` (`max_ask_depth`, по умолчанию 6):**
   - `ask_depth` инкрементируется на вложенном `ask`; при превышении → `409 Conflict` (`code: "ask_depth_exceeded"`).
3. **Детект циклов и взаимного ожидания (deadlock) на `ask`:**
   - Строим ориентированный граф активных ожиданий `W`: ребро `asker_member → target_member` для каждого `AskWait` в статусе `Waiting`.
   - Перед созданием нового `ask` от `S` к `T`:
     - Если `S == T` → `400 Bad Request` (`code: "self_target"`).
     - BFS/DFS по графу `W` из `T`: если достижим `S` (т.е. `S` прямо или транзитивно ждёт `T`, или `T` уже ждёт `S`!), → **`409 Conflict` (`code: "cycle_detected"`, `"обнаружен цикл ожидания: @alice → @bob → @alice"`)**.
   - Кроме того, для защиты от пинг-понга `handoff` (A → handoff → B → handoff → A → …):
     - Основной жёсткий ограничитель — `max_autonomous_hops`.
     - Дополнительный ранний детектор: если в рамках одной `chain_id` та же пара `(from, to, handoff)` повторяется > 2 раз подряд без сообщения пользователя → `409 Conflict` (`code: "handoff_loop_detected"`) + системное сообщение в чат.

### 6.5 Пауза, стопы, ошибки, лимиты, `permission_mode` и Inbox

- **Пауза (`auto_paused = true`):**
  - Влияет только на старт автономных запусков (`trigger: Ask | Handoff | AskResume`). Пользовательские сообщения (`trigger: User`) выполняются сразу.
  - Уже запущенные процессы спокойно дорабатывают текущий ход.
  - При `auto_paused = false` все `paused_by_gate` запуски немедленно выходят на диспетчеризацию.
- **Ошибки, таймауты, недоступность harness/провайдера, исчерпание квот:**
  - Watchdog (`src/watchdog.rs`) отрабатывает локально в рамках запуска: `extend_on_progress` (+10 мин при живом выводе), до `nudges` (по умолчанию 1) на обрезанный ответ, до `retry` (по умолчанию 1) на транзиентный сбой (`429`, `connection lost`, `timed out`) — в Crew retry повторяет тот же триггер в режиме `Handoff`/свежей сессии, не обращаясь к DAG `first_run`.
  - Если запуск всё же завершился `Failed`:
    - В Team Chat публикуется сообщение с `status: "failed"`, кратким описанием ошибки (первая строка `stderr` / exit code) и ссылкой на Details/stderr.
    - Все `AskWait`, ожидавшие этот запуск, переходят в `Failed`, и спросивший коллега возобновляется с честным уведомлением (`@bob failed: ...`).
    - Остальная команда и сам участник остаются работоспособными (можно сменить модель/harness через `update-node` и продолжить!).
- **`permission_mode` и Inbox (`ASK:` / ACP `request_permission`):**
  - Работают **без изменений** через существующие `questions::publish_questions`, `acp_exec::handle_permission_request`, `TrackedRun::answer_question` (`POST /api/runs/:id/answer`), и `Inbox` на desktop/phone!
  - Пока запуск ждёт ответа оператора на `ASK:`, его `InvocationStatus = WaitingOperator`, `TaskStatus = Waiting`, в Team Chat и карточке участника видна плашка с вопросом и кнопками вариантов ответа (отправляющими `POST /api/runs/:id/answer`), а `permits` (и `cwd_lock` в CLI-режиме) не расходуются впустую.

### 6.6 Поведение при перезапуске Zori (`settle_shutdown` и `load_run`)

1. **При graceful shutdown (`src/ui/router.rs:470-539`):**
   - `TrackedRun::shutdown()` останавливает все активные дочерние процессы; `session` сохраняется.
   - В `settle_shutdown`: для `RunKind::Crew` прерванные активные запуски фиксируются `InvocationStatus::Stopped` (`error = "interrupted by zori shutdown"`), **НО**:
     - уже idle-участники (`Pending | Done | Stopped | Failed`) остаются в своих статусах;
     - невыполненные `Queued` запуски и незакрытые `AskWait` сохраняются в `state.json` (при прерванном `target_invocation` соответствующий `AskWait` помечается `Stopped` либо переводится в `interrupted` — см. ниже).
2. **При старте и загрузке (`load_run`, `src/ui/runs.rs:1066-1228`):**
   - Для `RunKind::Pipeline` и `RunKind::Chat` поведение **не меняется ни на байт**.
   - Для `RunKind::Crew`:
     - Участники в `Done | Pending | Stopped | Failed` загружаются **без перевода в `Stale`**! Их `session`, `role`, `metrics`, `attempts`, `activity.jsonl` сохраняются полностью.
     - Только те участники, которые в момент внезапного крэша были `!status.is_terminal()` (`Running | Queued | Supervising | Waiting`), переводятся в `TaskStatus::Stopped` (не `Stale`!) с сохранением `session`, их открытый `AttemptSpan` закрывается, а их активный `CrewInvocation` помечается `InvocationStatus::Stopped` (`error: "interrupted by zori restart"`).
     - Если после крэша остались незавершённые `Queued` запуски или `WaitingReply` на прерванный запуск: планировщик **автоматически включает `crew.auto_paused = true`** и добавляет системное сообщение в Team Chat: `"Zori перезапущен. Прерванные запуски остановлены; автокоммуникация поставлена на паузу — нажмите Resume или отправьте новое сообщение."` (Безопасный restart: после перезапуска сервер никогда не начнёт самопроизвольно жечь токены без ведома оператора, при этом команда, сессии, история чата и артефакты полностью восстановлены и готовы к работе!)
     - Запускается фоновый `CrewCoordinator` для этого Crew run.

---

## 7. Управление контекстом и восстановление графа выполнения

### 7.1 Бюджеты контекста (что попадает в промпт и почему не вся история чата)

| Элемент | Native Resume | Новая сессия / без resume | Максимальный бюджет |
|---|---|---|---|
| Постоянные инструкции участника (`task.in`) | Уже в сессии | Включается полностью | Без искусственной обрезки (как в Pipeline) |
| Состав команды (имена + роли + статусы) | Только дельта при изменении состава | Полный список | ≤ 4 KiB |
| Цепочка связанных сообщений (`chain_id`) | Только входящее сообщение + `reply_to` (до 1 уровня) | До 6 последних сообщений текущей `chain_id` | ≤ 4 KiB (600 симв./сообщение) |
| Текст текущего обращения (или ответы `ask-resume`) | Полностью | Полностью | ≤ 16 KiB |
| Метаданные переданных артефактов (id, имя, размер, описание) | Полностью | Полностью | ≤ 2 KiB (содержимое читается по требованию через `zori crew artifact`) |
| Собственная история участника (`# Recent own history`) | Не дублируется (в сессии) | Последние `K=5` собственных запусков | ≤ 6 KiB (~1 KiB/запуск) |
| Скилл `zori-crew` + скиллы участника | Уже в сессии | Включаются полностью | ~4 KiB |
| Прочая история общего чата (чужие цепочки) | **Не передаётся** | **Не передаётся** | 0 байт (доступно по запросу через `zori crew history`) |

**Итого:** на resume агент получает ~0.5–3 KiB точной дельты; при новой сессии или stateless harness — ≤ 16–22 KiB структурированного контекста независимо от того, сколько тысяч сообщений прошло в команде за неделю.

### 7.2 Заложенная модель восстановления фактического графа выполнения

Каждый `CrewInvocation` хранит полный причинно-следственный кортеж:
- `id` (`inv-N`), `member`, `attempt_nonce` (`tasks/<member>/<nonce>/`)
- `chain_id` (группировка всех запусков от одного запроса оператора)
- `trigger` (`user | ask | handoff | ask-resume`), `trigger_message` (`msg-M`), `initiated_by`
- `parent_invocation` (`inv-P` — прямое ребро графа вызовов!)
- `fulfills_ask_id` (связь ответного ребра `ask-resume` с породившим `ask`)
- `input_artifacts[]` и `artifacts[]` (поток данных между узлами графа!)
- `status`, `started_at`, `ended_at`, `tokens`, `cost_usd`, `harness`, `model`

Этого 100% достаточно, чтобы в будущих итерациях (вне MVP) без единой миграции схемы:
1. Построить DAG фактического выполнения любой цепочки `chain_id` (узлы = `CrewInvocation`, рёбра = `parent_invocation` + `fulfills_ask_id`, метки рёбер = `trigger` + переданные `artifacts[]`).
2. Посчитать аналитику по цепочкам/участникам/стоимости/латентности.
3. Конвертировать успешную цепочку `chain_id` в воспроизводимый `flow.yml` (Pipeline), превратив каждый `CrewInvocation` в `Task` с `depends_on` по рёбрам `parent_invocation` и `in` из `trigger_message`.

---

## 8. Выделение общего ядра исполнения (`ExecutionCore`) из `exec_once`

### 8.1 Текущее состояние `exec_once` (`src/runner/run.rs:2548-3793` + `persist_attempt` `:3796-3843` + `commit_attempt` `:3870-3899`)

Аудит всех ~1246 строк `exec_once` показал 13 чётких фаз. Из них **только 3 фрагмента** специфичны для Pipeline/DAG:
1. `collect_patch_deps(&snap, task)` (`run.rs:2599-2604`) и заметки `skipped_patches` (`run.rs:2675-2712`).
2. `derby_dossier` (`run.rs:2728-2783`) и рендер промпта с `depends_on`/`team_context_and_skills` (`run.rs:2815-2855, 2948-2995`).
3. Оркестрационные скоупы `AgentScope::{Spawn,Feedback}` (`run.rs:3293-3315`) и политика сброса/перезаписи состояния ноды:
   - `reset_node` (`src/runner/run.rs:1183-1194`) сбрасывает `session=None`, `compare=None`, `derby=None`, `clear_details(transcript_reset)`, `exit_code=None`, `progress=default` (**без** `output`/`stderr`);
   - `output`/`stderr` заменяются внутри `exec_once` вызовами `replace_output`/`replace_stderr` (`~src/runner/run.rs:3770`; файлы `out.txt`/`err.txt` пишутся на `run.rs:3736-3737`);
   - история попыток ведётся через `Emitter::start_execution` (`src/state.rs:4963-4978`, пуш `AttemptSpan`), `Emitter::end_execution` (`src/state.rs:4980-4989`) и `commit_attempt` (`src/runner/run.rs:3870-3899`, вызовы `:2919`, `:3788`).

Все остальные 10 фаз (семафор, клейм директории попытки, `prepare_workspace`, планирование `argv`/сессий `coddy`/`pi`/`transcript`/`resume`, запись `prompt.txt`, сборка `env` + RAII-токен, `spawn_acp`/`spawn_captured`, парсинг JSONL/ACP выводов, классификация `Verdict` + `finish_group`, запись `out.txt`/`err.txt`/`stdout.log`/`meta.json`/manifest + `commit_attempt`) — **полностью общие**.

### 8.2 Интерфейс `src/runner/core.rs`

```rust
/// Как подготавливать промпт и сессию для одного хода в ExecutionCore.
pub(crate) enum TurnInput {
    /// Свежая сессия с уже отрендеренным полным промптом.
    Fresh {
        prompt: String,
        reset_policy: ResetPolicy,
    },
    /// Продолжение существующей сессии (native resume или Transcript).
    Resume {
        session: SessionRef,
        message: String,
        /// Для SessionRef::Transcript: из какой задачи читать прошлую попытку
        /// (в Pipeline Continue это source_node; в обычном Resume — сама task.id).
        transcript_source_node: Option<String>,
        /// В Crew для Transcript/stateless используется Fresh с rolling-окном,
        /// поэтому этот флаг остаётся true только для Pipeline-совместимости.
        allow_transcript_replay: bool,
    },
    /// Один итоговый ход Coddy после достижения agent.max_turns.
    CoddySummary {
        sessions_dir: PathBuf,
        session_id: String,
    },
}

/// Параметризует 4 точки жизненного цикла ноды:
/// 1) `reset_node` (`src/runner/run.rs:1183-1194`),
/// 2) `replace_output` / `replace_stderr` (`~src/runner/run.rs:3770`, файлы `out.txt`/`err.txt` `:3736-3737`),
/// 3) `Emitter::start_execution` (`src/state.rs:4963-4978`) / `Emitter::end_execution` (`src/state.rs:4980-4989`),
/// 4) `commit_attempt` (`src/runner/run.rs:3870-3899`, вызовы `:2919`, `:3788`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResetPolicy {
    /// Поведение Pipeline (байт-в-байт прежний state.json):
    /// - `reset_node` очищает session/compare/derby/clear_details/exit_code/progress;
    /// - `replace_output`/`replace_stderr` перезаписывают output/stderr ноды;
    /// - `start_execution` + `commit_attempt` ведут попытки как раньше.
    PipelineFull,
    /// Поведение Crew при новой сессии:
    /// - `reset_node` очищает ТОЛЬКО session/exit_code/progress (не вызывает clear_details и не трогает compare/derby);
    /// - перехват `replace_output`/`replace_stderr`: история turns/thoughts/tool_calls/output/stderr/attempts
    ///   в `activity.jsonl` сохраняется, а файлы новой попытки пишутся в `<attempt_dir>/{out.txt,err.txt,output.md}`;
    /// - `start_execution_attempt` (`state.rs:4963-4978`) + `end_execution` (`:4980-4989`) + `commit_attempt` (`run.rs:3870-3899`)
    ///   дописывают новый `AttemptSpan` с `nonce`/`invocation_id` и границами среза без стирания прошлых попыток.
    CrewKeepHistory,
    /// Ничего не сбрасывать в `reset_node` (Resume / CoddySummary);
    /// в Crew при Resume `replace_output`/`replace_stderr` также сохраняет накопленную историю.
    None,
}

/// Стратегия рабочей директории, выбираемая вызывающей стороной.
pub(crate) enum WorkspaceStrategy {
    /// Стандартный Pipeline: worktree/scratch/flow + патчи зависимостей.
    Pipeline {
        deps: Vec<(String, bool)>,
        fresh_workspace: bool,
    },
    /// Crew MVP: общий cwd (или task scratch), без worktree-патчей, с внешним cwd-локом.
    CrewShared {
        /// Захваченный до входа в ExecutionCore guard на cwd (освобождается после diff-захвата).
        capture_git_diff: bool,
    },
}

/// Политика выдачи scoped agent token.
pub(crate) struct TokenGrant {
    pub scopes: Vec<crate::control::AgentScope>,
    pub depth: u32,
    pub invocation_id: Option<String>,
}

/// Входные параметры одного хода.
pub(crate) struct TurnRequest<'a> {
    pub task: &'a Task,
    pub conn: &'a Connector,
    pub input: TurnInput,
    pub nonce_hint: &'a str,
    pub workspace: WorkspaceStrategy,
    pub token_grant: TokenGrant,
    pub extra_env: Vec<(String, String)>,
    pub supervision: Option<&'a Settings>,
    pub supervise_failures: bool,
    pub stop: &'a StopSet,
    /// Тег попытки для AttemptSpan (invocation_id в Crew, None в Pipeline).
    pub invocation_id: Option<String>,
    /// Писать ли дополнительно `output.md` рядом с `out.txt` (true в Crew).
    pub write_output_md: bool,
}

/// Структурированный результат одного хода.
pub(crate) struct TurnOutcome {
    pub nonce: String,
    pub attempt_dir: PathBuf,
    pub verdict: Verdict,
    pub status: TaskStatus,
    pub reply: String,
    pub stderr: String,
    pub session: Option<SessionRef>,
    /// True если ACP fallback с Notice (`src/runner/acp_exec.rs:1043-1121`, `new_session` на `:1089-1093`)
    /// пересоздал сессию вместо `session/load`.
    pub session_recreated: bool,
    pub usage: connectors::CliUsage,
    pub captured: Option<paths::Captured>,
    /// Для Crew: сгенерированный changes.diff (если были изменения в общем cwd).
    pub crew_diff: Option<PathBuf>,
    pub started_at: Option<u64>,
    pub ended_at: u64,
}
```

Чистая функция **`parse_harness_output`** (`src/runner/core.rs`) выносится из `src/runner/run.rs:~3460-3610` (codex `:3471`) без единой зависимости от `TrackedRun`/`Emitter`, что позволяет покрыть её прямыми юнит-тестами по всем встроенным harness.

### 8.3 Пошаговый рефакторинг без изменения поведения (этап `core-exec`)

1. **Шаг 1:** Выделить `parse_harness_output(...)` из `src/runner/run.rs:~3460-3610` в `src/runner/core.rs` + юнит-тесты парсера.
2. **Шаг 2:** Выделить `plan_turn_command(...)` (`run.rs:2932-3202`, планирование `argv`, `track_args`, `coddy`/`pi` session minting, `Transcript` replay `run.rs:3126-3160`, `resume_plan_with_options` `connectors.rs:1376`) в `src/runner/core.rs`.
3. **Шаг 3:** Добавить опциональные поля `nonce`/`invocation_id`/`turn_start..tool_end` в `AttemptSpan` (`src/state.rs:403-417`), расширить `Emitter::start_execution` (`src/state.rs:4963-4978`) методом `start_execution_attempt` (старый `start_execution` остаётся тонкой обёрткой с `None`), и параметризовать `reset_node` (`run.rs:1183-1194`), `replace_output`/`replace_stderr` (`~run.rs:3770`), `end_execution` (`state.rs:4980-4989`) и `commit_attempt` (`run.rs:3870-3899`, вызовы `:2919`, `:3788`) политикой `ResetPolicy`.
4. **Шаг 4:** Вынести `ExecutionCore::execute_turn(...)` в `src/runner/core.rs` (включая детект `session_recreated` по пути `acp_exec.rs:1075-1093`); перевести `TrackedRun::exec_once` (`run.rs:2548-3793`) на адаптер (~120–150 строк), готовящий `collect_patch_deps`, `derby_dossier`, `render_prompt`/`continuation_message`, и вызывающий `ExecutionCore::execute_turn`.
5. **Проверка нулевого изменения поведения:**
   - Юнит-тесты `core::tests`: запуск Crew с `ResetPolicy::CrewKeepHistory` сохраняет `attempts`/`turns`/`thoughts`/`tool_calls`/`output`/`stderr` и обнуляет `session`; Pipeline-адаптер (`ResetPolicy::PipelineFull`) даёт байт-в-байт прежний `state.json`.
   - Весь существующий набор Rust-тестов (`cargo test --locked`: ~593 lib + 9 ACP + 22 CLI) обязан пройти **без правки существующих тестов**.
   - Все существующие web-тесты (`node --test web/*.test.mjs`) и `cargo clippy --locked --all-targets -- -D warnings` и `cargo fmt --check` — полностью зелёные.
   - Отдельная сверка diff: публичные API `TrackedRun`, формат `state.json`, `manifest.json`, `meta.json` и `activity.jsonl` для Pipeline байт-в-байт совместимы.

---

## 9. UI/UX: Desktop и Phone

Дизайн полностью органичен в текущей палитре Polaris/Neon (`#0D0E16`, статусы `#45F6AA` done / `#FFBF4D` running / `#FF607D` failed / `#B592FF` selection halo), на тех же карточках `300×146 px`, `TurnBlock`, `PhoneDrawer` и `visualViewport`-компрессии клавиатуры.

### 9.1 Переключатель режимов и создание Crew

- В `DesktopRail` (`web/app.js:286`, кнопка создания на `:315`) рядом с кнопкой **New run** (или сплит-кнопкой `New ▾`): **New Pipeline** и **New Crew**.
- В списке запусков (`DesktopRail`, `PhoneRuns`, `Palette`): Crew-запуски помечаются компактным бейджем `CREW` и счётчиком активных агентов (`2 working` / `paused`). Planner-чаты (`kind === 'chat'`) по-прежнему живут в своей истории планнера и не засоряют список.
- При создании New Crew открывается пустой канвас в режиме `CREW` с преднастроенной кнопкой `+ Add member` (из Fleet / Husky / с нуля) и полем названия команды + рабочей директории (`RunConfigMenu`).

### 9.2 Desktop макет Crew

```text
┌──────────────┬───────────────────────────────────────────┬───────────────────────────────┐
│ Zori         │ [CREW] backend-squad  ● 1 working  [||]   │ Team Chat         [Artifacts] │
│ [+ New ▾]    │ [Pause auto] [Stop all] [Config ▾]        │ ───────────────────────────── │
│              ├───────────────────────────────────────────┤ ● @architect · 12:04  [Details]│
│ Runs         │  [+ Add member] [Fit] [Focus]             │   Выделил ExecutionCore в 3   │
│  [CREW]      │                                           │   шага. Детали в design.md.   │
│  backend-sq  │   ┌──────────────────┐ ┌────────────────┐ │   [📎 output.md] [📎 design.md]│
│  [PIPE]      │   │ @architect  DONE │ │ @dev   RUNNING │ │   → asked @dev   [Reply]      │
│  v0.7.11     │   │ codex/gpt-5.4    │ │ claude/sonnet  │ │                               │
│              │   │ System design    │ │ Rust backend   │ │ ◆ @dev · working (14s)  [Stop]│
│ Fleet        │   │ 18s · 3 turns    │ │ Reading run.rs │ │   chain-4 · hop 1/12 [Stop ch]│
│ Pipelines    │   │ ▁▂▅▃▁            │ │ ▁▃▆█▇▅         │ │                               │
│ Artifacts    │   └──────────────────┘ └────────────────┘ │ ───────────────────────────── │
│              │                                           │ To: [@architect ×] [@dev ×] │
│ ──────────── │   ┌──────────────────┐                    │ [@ autocomplete: @qa, ...]    │
│ Folder: /srv │   │ @qa         IDLE │                    │ ┌───────────────────────┬───┐ │
│ Version      │   │ agy/gemini-neon  │                    │ │ Написать команде...   │ ↵ │ │
│              │   │ E2E & QA         │                    │ └───────────────────────┴───┘ │
└──────────────┴───────────────────────────────────────────┴───────────────────────────────┘
```

**Детали Desktop-компонентов:**
1. **Канвас Crew (`web/canvas.js`, `web/graph.js`):**
   - Переиспользуем `Canvas`, `Card`, `Minimap`, `QuickAdd`, drag/pan/zoom/grid-snap/undo.
   - При `isCrew`: скрываем `<svg class="edges">`, `.port.in`/`.port.out`, `portDown`, `nearestOut` snap, кнопку `Duplicate`.
   - 2D авто-раскладка в `graph.js` (сетка `cols = min(3, ceil(sqrt(n)))`) при отсутствии сохранённых `pos`.
   - Карточка участника (`Card`): заголовок `@<id>`, подзаголовок `harness / model` + `role` (1 строка с ellipsis), статус (`IDLE`/`RUNNING`/`WAITING`/`QUEUED (2)`/`FAILED`), live `activity`, метрики (время, запуски/ходы, размер, токены/стоимость если есть, sparkline).
   - Клик по карточке:
     - Обычный клик — открывает `NodePanel` участника (или по Shift+клик / кнопка `@` на тулбаре карточки — добавляет `@member` в адресаты Team Chat!).
     - Кнопка `Details` на любом сообщении в Team Chat открывает `NodePanel` **сразу на конкретной попытке `attempt_nonce`** этого сообщения (с хлебной крошкой `← Team Chat` в шапке правой панели!).
2. **Team Chat (`web/crew.js`, на месте правой панели Planner `s.right === 'crew-chat'`):**
   - Переиспользует `TurnBlock` / `MD.render` / `useFollowTail` / `AskCard` / `PhoneDrawer`.
   - Каждое сообщение показывает:
     - Автора (`you` / `@architect` / `system`), бейдж типа (`ask → @dev` / `handoff → @dev` / `reply` / `result`), время, статус, компактные метрики (`18s · 1.4k tok`), ссылку **`Details`** (на `inv_id`/`attempt_nonce`), кнопку **`Reply`** (подставляет `reply_to` и автора в `to[]`).
     - Кликабельные чипы артефактов (`output.md`, `changes.diff`, опубликованные файлы) — клик открывает предпросмотр в `PhoneDrawer` (`<Report>` для `.md`, diff-подсветка для `.diff`, `<pre>` для текстов + Download).
     - Если сообщение породило активный запуск или активную цепочку — инлайн-кнопки **`Stop`** (запуск) и **`Stop chain`**.
   - **Композер Team Chat:**
     - Полоса выбранных адресатов `To: [@architect ×] [@dev ×]` (можно выбрать кликом на канвасе, кнопкой `Reply`, или вводом `@` в поле текста с выпадающим автодополнением `@name — role`).
     - Если `to[]` пуст — кнопка отправки заблокирована с подсказкой `Выберите адресата (@имя или клик по карточке)`. (Автоопределение адресата — вне MVP.)
     - Чекбокс/иконка `New session` (или действие в меню участника `Reset session`).
   - В шапке панели: переключатель `Chat | Artifacts` (общий ящик всех артефактов команды), индикатор `Auto-comm: ON | PAUSED` с кнопкой Pause/Resume.
3. **`NodePanel` на конкретной попытке (`web/panels.js:881, 958`):**
   - В шапке `NodePanel` в режиме Crew (и опционально Pipeline): выпадающий селектор **`Attempt: t1797874600 (inv-4) ▾`** + опция `All history`.
   - При выбранной попытке:
     - Вкладка **Transcript (`Chat`)**: показывает срез ходов именно этой попытки + раскрываемые блоки **`Tool calls`** (название, статус, exit_code, вывод) и **`Thoughts`** (если ACP), плюс события watchdog/harness.
     - Вкладка **Output / Brief**: показывает промпт (`prompt.txt`), полный `output.md` и `changes.diff` (если есть — с подсветкой `+`/`-`/`@@`; превью обеспечивается расширением whitelist `artifact_file_kind` в `src/ui/runs.rs:462-471` и crew-маршрутом `/crew/artifacts/:id`).
     - Вкладка **Settings**: редактирование `role`, `read_only`, `harness`/`model`, `in`, `skills`, `cwd`, `permission_mode` для idle-участника (кнопка `Save changes` → `POST /api/runs/:id/update-node`) + кнопка `New session` (`POST .../reset-session`, скрыта/неактивна при `resumable === false`).
     - Вкладка **Artifacts**: сейчас сами вкладки `Chat/Settings/Artifacts` (`web/panels.js:881, 958`) видны и на телефоне, но секция серверных «Run files» внутри `Artifacts` скрывается при `phone` (`web/panels.js:841-844`, `desktop=${!phone}` на `:978`). Для Crew список артефактов попытки (`output.md`, `changes.diff`, `published/*`) и их предпросмотр **доступны и на desktop, и на phone**!

### 9.3 Phone макет Crew (`web/phone.js`)

Чат — полноценный основной интерфейс без необходимости открывать канвас!

```text
┌────────────────────────────────────┐
│ ← backend-squad    [Pause]  [···]  │  ← RunSheet: Stop all, Add member, Config
├────────────────────────────────────┤
│ ⚡ @dev working (14s) [Stop] [Ch×] │  ← Полоса «кто работает» (тап → Details)
├────────────────────────────────────┤
│ [  Chat  ]  [ Team (3) ] [ Files ] │  ← Подвкладки Crew (Chat открыт сразу!)
├────────────────────────────────────┤
│                      ┌───────────┐ │
│                      │ @architect│ │  ← Правый якорь оператора (как в v0.7.8)
│                      │ проверь   │ │
│                      └───────────┘ │
│ ● @architect · 12:04     [Details] │
│   Выделил ExecutionCore в 3 шага.  │
│   [📎 output.md] [📎 design.md]    │
│   → asked @dev            [Reply]  │
│                                    │
│ ? @dev спрашивает (ASK)            │  ← Инлайн AskCard с кнопками ответа
│   [Вариант A] [Вариант B]          │
├────────────────────────────────────┤
│ To: [@dev ×] [+ @]                 │  ← Пикер адресатов (bottom sheet / @)
│ ┌──────────────────────────┐  (↑)  │  ← 16px capsule, .kb-open visualViewport
│ │ Сообщение...             │       │
│ └──────────────────────────┘       │
└────────────────────────────────────┘
```

- **Переиспользование:** `PhoneDrawer` (bottom-sheet для пикера адресатов, превью артефактов, меню Stop запуск/цепочка), `usePhoneKeyboard` (`web/phone.js:246`, добавляем `.crew-compose`), `TurnBlock` с правыми якорями оператора (`v0.7.8`), `.zr-graph.list-view` для подвкладки `Team` (карточки участников → тап открывает `NodePanel` с `phone`), `PhoneInbox` (открытые `ASK:` вопросы Crew-участников автоматически попадают в глобальный `Inbox`!).

---

## 10. Детальный план Run B и тест-план

### 10.1 Граф этапов и зависимостей Run B

```text
[1. core-exec (codex)]
         │
         ├───────────────────────────┐
         ▼                           ▼
[2a. crew-backend (codex)]    [2b. crew-ui (agy)]   ← параллельно по контракту §4!
         │                           │
         └─────────────┬─────────────┘
                       ▼
           [3. integrate (devin)]
                       │
                       ▼
           [4. review (независимое)]
                       │
                       ▼
           [5. polish (фиксы, CI, docs, .omut)]
```

*Worktree-воркспейсы, `max_parallel: 2`. Все `cargo test` на этой машине запускаются с изолированным `CARGO_TARGET_DIR` (см. `.omut/local/instance.md`).*

### 10.2 Детализация этапов

| Этап | Исполнитель | Зависимости | Конкретные файлы | Ожидаемый результат | Критерии приёмки |
|---|---|---|---|---|---|
| **1. `core-exec`** | `codex` | — | `src/runner/core.rs` (новый), `src/runner/run.rs`, `src/runner/mod.rs` (или `src/runner.rs`), `src/state.rs` (`AttemptSpan` поля + `start_execution_attempt`) | Из `exec_once` (`run.rs:2548-3793`) + `persist_attempt` (`:3796-3843`) + `commit_attempt` (`:3870-3899`) выделены `ExecutionCore`, `TurnRequest`, `TurnOutcome`, `ResetPolicy` (параметризующая `reset_node@1183`, `replace_output/replace_stderr@~3770`, `start_execution@4963`, `commit_attempt@3870`), `parse_harness_output`, `plan_turn_command`. `TrackedRun::exec_once` стал тонким DAG-адаптером. | `cargo fmt --check`, `clippy -D warnings`, **все существующие 593 lib + 9 ACP + 22 CLI + web-тесты зелёные без правок старых тестов**; новые юнит-тесты `core::tests` на `parse_harness_output`, `AttemptSpan` границы, `ResetPolicy::CrewKeepHistory` (сохраняет `attempts`/`turns`/`output`/`stderr`, обнуляет `session`) и байт-в-байт `state.json` для Pipeline. |
| **2a. `crew-backend`** | `codex` | `core-exec` | `src/config.rs`, `src/state.rs`, `src/artifacts.rs`, `src/control.rs`, `src/skills.rs`, `skills/zori-crew.md`, `src/team.rs`, `src/gc.rs`, `src/crew/{mod,model,scheduler,context,diff,tests}.rs`, `src/runner/graph.rs`, `src/runner/paths.rs`, `src/ui/{router,state,runs,control,spec,crew}.rs`, `src/cli_runtime.rs`, `src/main.rs` | Полная backend-реализация Crew: модель (`CrewConfig.max_parallel`, `CrewConfig.skill`, `Task.read_only`), миграция `kind`/`is_chat`, HTTP API (§4.2), SSE (§4.3, включая новое поле `resumable: bool` в `compact_node_json`), CLI `zori crew ...` (§4.4), скилл `zori-crew` через хук `attach_crew_skill`, `# Zori crew context`, планировщик (FIFO, crew-дефолт `max_parallel = 2`, `cwd` RwLock с `read_only`, новый `src/crew/diff.rs` temp-index в обход env-скраба, `ask`/`handoff`/`reply`, цикл/бюджет/fan-out резерв, пауза, stop запуск/цепочка, `remove` обеих сторон `AskWait`), перезапуск (`load_run`), защита в `gc.rs`, расширение `artifact_file_kind` (`output.md`/`changes.diff`), срез `node_details?attempt=`. | Все новые Rust unit + integration тесты в `src/crew/tests.rs`, `src/ui/ui_tests.rs`, `tests/cli.rs` зелёные; `cargo fmt`, `clippy -D warnings`, `cargo test --locked` зелёные; контракт JSON точно соответствует §4. |
| **2b. `crew-ui`** | `agy` | `core-exec` (или старт параллельно с `crew-backend` после фиксации ADR §4!) | `web/crew.js` (новый), `web/store.js`, `web/app.js`, `web/desktop.js`, `web/canvas.js`, `web/graph.js`, `web/panels.js`, `web/node-transcript.js`, `web/phone.js`, `web/styles.css`, `src/ui/router.rs` (`WEB_FILES` — в `integrate` или в ветке UI), `web/crew.test.mjs` (новый) | Полный фронтенд Crew: New Crew / Pipeline switcher, канвас без рёбер с 2D-сеткой и карточками `@name`/роль/активность/метрики, Team Chat (desktop + phone) с `@`-автодополнением, Reply, выбором с канваса, артефактами и Details → `NodePanel` на попытке с `tool_calls`/`thoughts`/`changes.diff`, полосой «кто работает» и Stop запуска/цепочки на телефоне. | `node --check web/*.js`, `node --test web/*.test.mjs` (все старые + новый `web/crew.test.mjs`), моковый рендер desktop + phone без консольных ошибок и горизонтального overflow. |
| **3. `integrate`** | `devin` | `crew-backend`, `crew-ui` | Слияние веток, `src/ui/router.rs` (`WEB_FILES`), `web/crew.e2e.mjs` (новый Playwright E2E), скрипт `tests/fixtures/fake-crew-harness.sh` | Сквозная связка backend + embedded UI; проверка реального бинаря (без `ZORI_WEB_DIR`!). | Все Rust-гейты + все web unit + новый Playwright E2E (desktop 1280×860 + phone 390×844) + тест перезапуска процесса `zori ui` + живой smoke с 2 разными реальными harness. |
| **4. `review`** | независимая модель (другое семейство) | `integrate` | Ревью полного диффа | Проверка безопасности токенов/путей, гонок планировщика, утечек блокировок, обратной совместимости Pipeline/GC/SSE, соответствия всем 11 пунктам MVP. | Отчёт без незакрытых Blocker/High замечаний. |
| **5. `polish`** | `codex`/`devin` | `review` | Фиксы по ревью, `docs/guide.md`, `.omut/{brief,log,threads/crew}.md` | Закрыты все findings, обновлена документация, чистый CI. | Полный прогон всех CI-гейтов (`fmt`, `clippy`, `cargo test`, `web/*.test.mjs`, `crew.e2e.mjs`, `git diff --check`). |

### 10.3 Тест-план и матрица покрытия 11 пунктов критерия MVP

#### А. Rust unit & integration тесты (`src/crew/tests.rs`, `src/ui/ui_tests.rs`, `tests/cli.rs`)
1. **Обратная совместимость:** загрузка legacy `state.json` (Pipeline и `is_chat: true`), загрузка legacy `flow.yml`, `zori gc` на Crew run всегда `protected (crew-run-protected)` и в dry-run, и в `--apply`.
2. **Валидация Crew и скилл `zori-crew`:** запрет `depends_on`, `${steps.*}`, `reviews`, `wire`/`unwire`, зарезервированных имён и `.` в `task.id`; разрешение пустого `in`; редактирование idle-участника через `update-node` (включая `role`, `read_only`) со сбросом `session` и пересчётом `resumable` при смене harness/model; `patch_graph` пропускает `RunKind::Crew` (не попадает под chat-гейт `control.rs:823-828`) и не автозапускает добавленные ноды; встроенный `zori-crew` попадает в промпт автоматически через `attach_crew_skill` без ручного `skills: [zori-crew]`, `crew.skill: false` его отключает, а `zori-skills/zori-crew.md` переопределяет built-in.
3. **Планировщик и лимиты:** FIFO на участника; при `flow.max_parallel: None` и `crew.max_parallel: None` fan-out на `N > 2` участников держит одновременно активными **≤ crew-дефолта (`2`)** (не unbounded!); параллелизм двух независимых участников (`@a @b`); `cwd` `RwLock` (два `read_only: true` или `plan`-читателя параллельно, в т.ч. для harness без `permission_modes` вроде `pi`/`echo`, без генерации `changes.diff`; два writer-а последовательно; два writer-а в разных `cwd` параллельно); порядок локов без голодания `max_parallel`.
4. **`ask` / `handoff` / `reply` и удаление участников:** одиночный `ask` → завершение отправителя → ответ адресата с артефактами → авто-resume отправителя; fan-out `ask` к 2 коллегам и проверка инварианта резерва бюджета (`autonomous_hops_used + reserved_ask_resumes + N + needs_resume_reserve <= limit`); транзитивный `ask` + `handoff`; ошибка адресата разблокирует `ask`; **удаление `asker_member` в `WaitingReply` (при `TaskStatus == Done`)** → `AskWait = Cancelled`, барьер закрыт, адресат не «кричит в пустоту» и цепочка не зависает; удаление `target_member` возобновляет аскера с уведомлением; детект цикла `A→B→A` (`409 cycle_detected`); исчерпание `max_autonomous_hops` (`409 budget_exhausted`); пауза/возобновление `auto_paused`; stop одного запуска и stop всей цепочки.
5. **Безопасность токенов и env:** `AgentScope::Crew` запрещает чужой `run_id`, `/patch`, `/spawn`, `/verdict`, `/crew/messages` (операторский), `/crew/pause`, `/crew/chains/.../stop`; агент, подделавший `ZORI_INVOCATION_ID`, `--run` или поля автора/запуска в теле запроса, не может опубликовать чужой запуск (`403`/`401` — сервер доверяет только `AgentClaims`); `ZORI_INVOCATION_ID` (вместе с 4 существующими `ZORI_*`) вычищается в `run.rs:3283-3292` и не наследуется дочерним процессом без перевыдачи; отзыв токена сразу после завершения запуска (`401`); symlink-traversal в `crew/artifacts/:id` блокируется (`O_NOFOLLOW` + `canonicalize`).
6. **Неинвазивный `changes.diff`:** в грязном Git-репозитории (с уже staged и untracked файлами пользователя) запуск агента изменяет один файл → `changes.diff` содержит ТОЛЬКО изменение этого запуска, реальный `.git/index` не изменён, `target/` (и все 18 правил `CAPTURE_GENERATED_RULES`) исключены, а подмена `GIT_INDEX_FILE`/`GIT_DIR` в env агента/окружения не влияет на снимок (отдельный спавн `git` в `src/crew/diff.rs` в обход env-скраба `worktree.rs:931-948`).
7. **Срез `node_details?attempt=` и whitelist артефактов:** 2 последовательных запуска одного участника → `?attempt=r0` и `?attempt=t...` возвращают строго свои `turns`, `tool_calls`, `thoughts`, `output.md`, `changes.diff`; `output.md` и `changes.diff` доступны через расширенный `artifact_file_kind` и через `/crew/artifacts/:id`.
8. **Stateless / no-resume harness:** ветка `can_native_resume` опирается на `conn.transcript_chat` и `SessionRef::Opaque | SessionRef::Transcript` (без несуществующих вариантов); кастомный harness без нативного resume (и `transcript_chat`-harness) получает `# Recent own history` последних K запусков вместо безразмерного Transcript-replay и корректно продолжает работу; `compact_node_json` и `GET /crew/state` отдают `resumable: false`; `reset-session` очищает `session`, сохраняя историю.
9. **Тест перезапуска (реальный процесс/состояние):** `start → send → ask → reply → shutdown/kill → load_run` — сохраняются команда, роли, `session`, все `CrewMessage`, `CrewInvocation`, артефакты; прерванный запуск → `Stopped`, `auto_paused = true`; последующее сообщение пользователя продолжает диалог в сохранённой сессии!

#### Б. Web unit-тесты (`web/crew.test.mjs`)
- Парсинг и автодополнение `@mention` (включая исключение невалидных символов, дедупликацию `to[]`), Reply-связка, добавление/удаление адресатов с канваса, инкрементальный курсор `crew/messages?after_seq=` (с коалесингом in-flight запросов при fan-out), `foldedGraph`/2D-сетка без рёбер в `graph.js`, карточка stateless-harness получает бейдж по новому полю `resumable: false` из `compact_node_json`, рендер `NodePanel` по конкретной попытке с превью `output.md`/`changes.diff` на desktop и phone, phone-макет (`Team`, `Chat`, `Files`, `kb-open`).

#### В. Playwright E2E со скриптовым fake-harness (`web/crew.e2e.mjs`)
Запускается против **реального бинаря `zori ui`** (встроенные `WEB_FILES`, `ZORI_RUNS_ROOT` во временной директории) со скриптовым custom harness `tests/fixtures/fake-crew-harness.sh` (настоящий shell-скрипт, читающий `ZORI_NODE_ID`, `ZORI_TOKEN`, `ZORI_ENDPOINT`, вызывающий реальный `zori crew publish` и `zori crew say --to ... --ask|--handoff`, пишущий файл в общий `cwd` для `changes.diff`, имитирующий длинный ход для проверки Stop, и поддерживающий маркер `ASK:`):
- Прогоняется на **Desktop (1280×860)** и **Phone (390×844 touch)**.

#### Г. Живой smoke-тест с 2 разными реальными harness
Мини-команда из 2 участников (например, `@architect` на `codex` в режиме `plan` + `@dev` на `claude` или `agy`/`opencode` в тестовом Git-репо) с реальным вопросом пользователя → `@architect` делает `--ask` к `@dev` → `@dev` публикует артефакт → `@architect` резюмируется и отвечает пользователю → проверка перезапуска `zori ui` и продолжения диалога.

#### Д. Матрица покрытия 11 пунктов критерия готовности MVP

| Пункт критерия MVP | Чем проверяется |
|---|---|
| 1) Создать команду из нескольких постоянных агентов с разными harness и ролями | Rust API (`POST /api/crews`) + Playwright E2E (создание через UI) + живой smoke (2 harness) |
| 2) Настроить их на канвасе (добавить, редактировать, переместить, удалить) | Rust (`patch_graph` включая `remove` в `WaitingReply`, `update-node` на idle включая `role`/`read_only`) + `web/crew.test.mjs` + Playwright E2E |
| 3) Написать одному в общем чате (`@`, клик по карточке, Reply) | `web/crew.test.mjs` + Playwright E2E (desktop + phone) |
| 4) Получить краткий ответ с подробными артефактами (`output.md`, `changes.diff`, `publish`) | Rust (`crew::tests`, `diff::tests` с грязным репо и проверкой env, `artifact_file_kind`) + Playwright E2E (превью артефактов на desktop + phone) |
| 5) Продолжить диалог с сохранением контекста (resume) | Rust (проверка `ExecMode::Resume`, `can_native_resume` для `transcript_chat`/`Opaque`, сохранение `SessionRef`, `ResetPolicy::CrewKeepHistory`) + `web/crew.test.mjs` (`resumable`) + Playwright E2E + живой smoke |
| 6) Увидеть, как агент сам обращается к другому (`--ask`, `--handoff`) | Rust (`attach_crew_skill`, антиспуфинг `AgentClaims`, crew-дефолт `max_parallel=2`) + Playwright E2E (`fake-crew-harness.sh` вызывает реальный `zori crew say`) + живой smoke |
| 7) Убедиться, что второй получил результаты/артефакты первого | Rust (проверка `input_artifacts` и промпта второго) + Playwright E2E (второй читает `zori crew artifact` и цитирует) |
| 8) Наблюдать дальнейшее взаимодействие (`ask` → `reply` → resume первого) | Rust (включая fan-out резерв бюджета и `WaitingReply`) + Playwright E2E (включая live SSE-обновления и полосу «кто работает» на phone) |
| 9) Открыть подробности любого выполнения (конкретная попытка: Transcript, tool calls, Output, Diff, Brief) | Rust (`node_details?attempt=`, `DetailChannels::ALL`) + Playwright E2E (клик `Details` на раннем и позднем сообщении, desktop + phone) |
| 10) Вмешаться или остановить (Pause auto, Stop запуска, Stop цепочки, ответ на `ASK:`, новое сообщение) | Rust + Playwright E2E (desktop + phone) |
| 11) Перезапустить Zori и продолжить с сохранённой командой и историей | Rust restart-test + Playwright E2E (перезапуск процесса `zori ui` на том же `--runs-root` и продолжение диалога) |

---

## 11. Риски, открытые вопросы к оператору и границы вне MVP

### 11.1 Технические риски и митигации

| Риск | Вероятность / Влияние | Митигация в дизайне |
|---|---|---|
| **Регрессия Pipeline при выносе `ExecutionCore`** | Средняя / Высокое | Выделено отдельным этапом `core-exec` с нулевым изменением существующих 590+ Rust-тестов до начала кода Crew. |
| **Забывчивые модели игнорируют `zori crew say` или печатают 10 KB в stdout** | Высокая / Среднее | Полный stdout всегда автоматически сохраняется в `output.md`, а в Team Chat идёт безопасный срез ≤ 2000 символов со ссылкой на `output.md`. Текст никогда не парсится на маршрутизацию. |
| **Раздутие `state.json` у долгоживущей команды** | Средняя / Среднее | Тяжёлые транскрипты уже оффлоадятся в `activity.jsonl` (`v0.7.7`); тела сообщений ограничены 16 KiB; SSE `/ui-events` передаёт только компактную сводку `crew` + ленивую подгрузку по `after_seq`. В пост-MVP при росте > 5000 сообщений `crew.messages` легко выносится в отдельный `crew-messages.jsonl` по схеме `activity.jsonl`. |
| **Конфликт в общем `cwd` между писателем и `git diff` пользователя** | Средняя / Высокое | Эксклюзивный `RwLock::write` на канонический `cwd` + неинвазивный diff через временный `GIT_INDEX_FILE` (`pre.index`/`post.index`). Пользовательский `.git/index` не затрагивается. |
| **Взаимная блокировка `cwd_lock` и `max_parallel` semaphore** | Низкая / Высокое | Жёсткий инвариант порядка захвата: сначала `cwd_lock`, затем `max_parallel` permit; оба прерываются по `StopSet`. |
| **Протухание/недоступность сессии у провайдера при resume** | Средняя / Среднее | Автоматический однократный fallback на свежую сессию с `# Recent own history` + системная заметка в транскрипте. |
| **Невалидный `ZORI_WEB_DIR` / кэш `/srv/dev/cargo-target`** | Высокая (локальный хост) / Низкое | В `integrate` и `polish` обязателен прогон с изолированным `CARGO_TARGET_DIR` и проверка встроенного `WEB_FILES` без `ZORI_WEB_DIR` (`.omut/local/instance.md`). |

### 11.2 Открытые вопросы к оператору (для подтверждения до старта Run B)

1. **Автопауза после перезапуска при наличии прерванных/ожидающих запусков (§6.6):** в ADR предложено при рестарте с незавершёнными очередями/цепочками автоматически включать `auto_paused = true` (чтобы сервер не начал автономно тратить токены сразу после ребута), при этом команда и история полностью доступны, а оператор нажимает `Resume` или пишет новое сообщение. Подтверждаете, или при чистом рестарте `Queued`-очередь должна возобновляться автоматически?
2. **Поведение очереди участника в состоянии `WaitingReply` (§6.2):** в ADR предложено, что пока `@alice` ждёт ответа от `@bob` на свой `--ask`, новые сторонние сообщения в очередь `@alice` ждут завершения её консультации (не перебивая её контекст посередине задачи), а её собственный `AskResume` имеет приоритет. Подходит, или операторское сообщение должно перебивать ожидание сразу?
3. **Явный флаг `read_only: bool` вместо выведения из `permission_mode` (§3.1, §6.2):** поскольку `effective_permission_mode` (`src/runner/env.rs:58-72`) возвращает `Option` (`None` трактуется как `Bypass`), а у `pi`/`echo`/`prompt` список `permission_modes` пуст (`src/connectors.rs:70, 484-485`), в ADR введён явный флаг `Task.read_only: bool` с фолбэком на `permission_mode == plan` только для harness, объявляющих `permission_modes` (это снимает ложные write-локи и пустые `changes.diff`). Подтверждаете решение в пользу явного `read_only: bool`?
4. **Защита от `zori gc` (§3.5):** в MVP Crew-запуски полностью защищены (`crew-run-protected`) без исключений. Нужно ли уже в MVP иметь явный флаг `zori gc --include-crew` или удаление старой команды — отдельная будущая операция (например, `Archive`/`Delete Crew` в UI)?
5. **Автоприкрепление `output.md`:** прикреплять `output.md` ко всем ответам агента (даже коротким на 2 строки) или только когда вывод превышает порог (например, > 1500 символов) либо содержит markdown-блоки, при этом сам файл `output.md` на диске пишется всегда?
6. **Crew-дефолт `max_parallel = 2` (§3.1, §6.2.2):** в отличие от Pipeline (`flow.max_parallel: None` → неограниченный `Semaphore::MAX_PERMITS`, `src/runner/run.rs:368-379`), для Crew задан собственный дефолт `CrewConfig.max_parallel = 2`, чтобы fan-out не порождал неконтролируемую лавину процессов. Подтверждаете дефолт `2` (или предпочитаете другое значение, например `3` или `4`)?
7. **Инвариант бюджета цепочки при fan-out `--ask` (§6.4.1):** при `max_autonomous_hops = 12` и `max_ask_depth = 6` в ADR предложено, что множественный `--ask` на `N` адресатов в одном ходе тратит `N` слотов на целевые запуски и резервирует ровно **1** слот на единое объединённое возобновление `ask-resume` барьера отправителя (а не `N` отдельных резервов). Подтверждаете этот инвариант бюджета?

### 11.3 Что явно вне MVP

- Автоматическое определение адресата без `@mention`/выбора (роутер/триаж-модель).
- Временные анимированные линии коммуникаций между карточками на канвасе.
- Визуализация графа фактического выполнения цепочки (данные полностью сохраняются в `CrewInvocation` уже в MVP, UI-граф — следующая итерация).
- Конвертация цепочки Crew в сохраняемый Pipeline (`flow.yml`).
- Изолированные per-member Git worktree и автоматический мерж патчей между участниками Crew.
- Архивирование/удаление Crew через UI и ротация `crew.messages` в отдельный JSONL-журнал (потребуется при десятках тысяч сообщений).
- Голосовой ввод / пуш-уведомления на мобильный.
