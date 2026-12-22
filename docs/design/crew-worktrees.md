# ADR: Изолированные worktree участников Crew и обмен изменениями через trunk

- Статус: **принято** (2026-12-22, `@architect`, crew `zori-dev-team`); оператор подтвердил все шесть рекомендаций §12
- Продолжает: `docs/design/crew.md` §11.3 («изолированные per-member Git worktree и автоматический мерж патчей»)
- Опирается на: D8 (worktree в Pipeline), D16 (игнорируемые пути не захватываются), D17 (zori-owned temp и кэш сборки на задачу), D18 (GC трогает только пространство имён `zori/<run-id>/*`)

## 0. Коротко

Каждый участник-писатель работает в **собственном долговременном worktree** `<run>/worktrees/<member>` на ветке `zori/<run>/<member>`. Изменения между участниками ходят через **trunk**, ветку интеграции команды `zori/<run>/crew`. Она живёт в zori-owned worktree `<run>/worktrees/.trunk`. Цикл хода:

1. **sync**: перед ходом worktree участника подтягивает trunk (обычно fast-forward).
2. **run**: агент работает. Захватывается коммит-осознанный дифф (§6).
3. **turn commit + integrate**: zori коммитит результат хода в ветку участника и мержит её в trunk под мьютексом интеграции run'а. Всё это происходит **до** публикации сообщений и до старта дочерних вызовов.
4. **land**: явная операция (оператор или участник с правом) переносит trunk в целевую ветку основного checkout'а. Это fast-forward или squash-коммит, и он выполняется только если git сам считает это безопасным.

Конфликт интеграции не роняет команду. Ветка участника остаётся, а участнику ставится в очередь ход `integration-fix` с маркерами конфликта прямо в его worktree. Ход тратит hop из бюджета цепочки.

Семантика для пользователя сохраняется: «все видят результат друг друга», как сегодня в общем `cwd`. Меняется механика. Вместо эксклюзивного write-lock на весь ход изменения сериализуются в короткой точке интеграции, а основной checkout оператора не трогается.

## 1. Что показали реальные прогоны (`zori-dev-team`, `zori-2ddev-2dteam-1797914814232`)

Других Crew-прогонов на хосте нет (`grep kind:crew` по `zori-runs/*/state.json`).

| inv | участник | триггер | ход, с | write-lock | `changes.diff` | что трогал |
|---|---|---|---|---|---|---|
| inv-3 | frontend (agy) | user | 196 | да | **855 485 B, 69 файлов** (art-8) | ничего своего: `git merge origin/main` (FF `5014820→0ae757a`, reflog `HEAD@{1797915394}`) |
| inv-6 | designer (codex) | ask | 59 | да | 6 KB, 3 файла | только `.omut/brief.md`, `.omut/log.md`, `.omut/threads/rail-create.md` |
| inv-12 | frontend | ask-resume | 257 | да | 18 KB, 8 файлов | `web/*` + те же 3 файла `.omut` |
| inv-18 | release (devin) | user | **1887** | да | 16 KB, 7 файлов | `Cargo.*`, `release.yml`, release notes + те же `.omut`; коммиты `d7fa7f5`, `97b1394` прямо в `main` основного checkout'а, push, tag |
| inv-25 | backend (devin) | user | 229 | да | — | только чтение |

Ни у одного участника не стоит `read_only`. Все вызовы шли последовательно: фактического параллелизма в прогоне не было.

Выводы, которые определяют дизайн:

- **F1. Атрибуция ломается на движении HEAD. Это баг уже сейчас, в shared-режиме.** `src/crew/diff.rs` сравнивает снимок дерева до хода со снимком после. Поэтому `git pull`/`merge` агента приписывается ему как его изменения. art-8 (835 KiB чужого кода Crew MVP) ушёл дизайнеру во `input_artifacts` и попал в его промпт (`tasks/designer/r0/prompt.txt:33`). В worktree-режиме та же ошибка ещё и протащила бы upstream в trunk как «работу участника». Исправление в §6, этап P0.
- **F2. Мета `.omut` — горячая точка: 4 из 4 пишущих ходов правили `brief.md` и `log.md`.** `AGENTS.md` требует этого от каждого агента. Проверено на реальных файлах (временный репозиторий на альтернатах `.git/objects`): две параллельные записи в верх `log.md` дают конфликт при обычном 3-way, а при `merge=union` (через zori-owned `core.attributesFile`) сливаются чисто. Абзац «Now» в `brief.md` переписывается целиком, union для него семантически неверен: остались бы оба абзаца, «спроектировано» и «реализовано». Это решается ходом `integration-fix`, а не механикой.
- **F3. Продуктовый код в этом прогоне не пересекался.** `web/*` трогал только frontend, релизные файлы только release. При последовательных ходах и sync перед ходом конфликтов было бы **ноль**. Конфликты появляются только при перекрытии пишущих ходов во времени, то есть ровно в том сценарии, ради которого нужна изоляция.
- **F4. Длинный ход держит общий `cwd` целиком.** Release держал write-lock 31 минуту (сборка и ожидание CI). Любой другой пишущий участник все это время стоял бы в очереди, а оператор не мог безопасно править основной checkout.
- **F5. Участники работают прямо в checkout'е оператора.** Агент сделал FF своей локальной `main`, release коммитил, тегал и пушил из `/srv/dev/zori`. В изолированном режиме нужна явная операция **land** (§5) и правила для «релизного» участника.
- **F6. Сессии привязаны к `cwd`.** Все ходы шли через native resume (`fresh_session: false`), а хранилища сессий у CLI привязаны к `cwd` (`src/runner/run.rs:1134-1137`, `:1571-1573`). Поэтому путь worktree участника должен быть **стабильным на всю жизнь участника**, а не создаваться на каждый ход. Смена режима существующей команды требует свежей сессии.
- **F7. Окружение ограничено.** git 2.34.1: нет `merge-tree --write-tree` (появился в 2.38), значит мержить нужно в настоящем worktree. На `/srv/dev` свободно 6.7 GB. Checkout весит десятки MB, а кэши сборки уже сейчас отдельные на каждого участника (`zori-owned/build/<member>/cargo-target`, D17), так что worktree не добавляют стоимости сборки.

## 2. Решение и отвергнутые альтернативы

**Принято: trunk + долговременные worktree участников + интеграция при settle хода + явный land.**

Отвергнуто:

- **Патчи только вдоль сообщений** (как рёбра Pipeline: ответ на ask несёт патч, получатель его накатывает). Это ломает реальный сценарий из прогона: «Давай выкатывать правки» к `@release` — новая цепочка без ссылки на работу frontend. Пользователь ожидает общего состояния команды.
- **Свежий worktree на каждый ход** (как попытки Pipeline с `reset --hard base`). Ломает native resume (F6) и теряет незакоммиченный контекст между ходами.
- **Линейный trunk через rebase веток участников.** Переписывает историю под живой сессией агента: агент помнит хеши и ветку. Merge-коммиты в trunk — внутренняя кухня, наружу land отдаёт squash (§5).
- **Плоские диффы через `git apply --3way` на временном индексе.** Теряется история (`git log`/`blame` в worktree участника) и merge-драйверы. Отказ от `merge-tree` вынужденный (F7).
- **Оставить общий `cwd` и только расширить lock до уровня файлов.** Агенты не объявляют заранее, что будут трогать, а основной checkout оператора остаётся незащищённым (F5).

## 3. Модель и конфигурация

```yaml
mode: crew
cwd: /srv/dev/zori
crew:
  workspace: worktree        # shared (поведение v0.8) | worktree
  integration:
    union_paths: [".omut/log.md"]   # merge=union только для интеграции zori
    fix_attempts: 1          # сколько ходов integration-fix до эскалации оператору
  land:
    target: main             # по умолчанию ветка, на которой был основной checkout при создании
    mode: squash             # squash | merge
    members: [release]       # кому разрешён `zori crew land` (оператору всегда)
  link_ignored: [".omut/local"]     # игнорируемые git'ом пути, которые симлинкуются в worktree
```

- `CrewConfig.workspace: Option<CrewWorkspace>`, по умолчанию `shared`, чтобы существующие команды не менялись молча. Дефолт для **новых** команд вынесен в §12.
- Раскладка: `<run>/worktrees/<member>` (тот же `RunDirs::worktree_dir`, `src/artifacts.rs:266`) и `<run>/worktrees/.trunk`. Ветки `zori/<run-id>/<member>` и `zori/<run-id>/crew` лежат в пространстве имён, которое уже признаёт D18.
- `<run>/crew-trunk.json`: `{repo_root, target, base_commit, trunk_head, upstream_synced_at, integrations:[{inv, member, from, to, status}]}`.
- `read_only` участник тоже получает worktree, синхронизированный с trunk (чтение актуального состояния команды), но пропускает захват и интеграцию.
- Участник с `workspace: task` или явным `cwd` работает как раньше: scratch или явный путь, без интеграции.
- Shared и worktree участники в одной команде **не смешиваются** в v1: валидатор отклоняет `workspace: flow` у участника при `crew.workspace: worktree`. Смешение порождает две «правды» (основной checkout и trunk).

## 4. Жизненный цикл хода в режиме worktree

Порядок встраивается в `CrewCoordinator` (`src/crew/scheduler.rs:1505-2030`) и в новую стратегию `WorkspaceStrategy::CrewWorktree` в `ExecutionCore` (рядом с `CrewShared`, `src/runner/core.rs:862-890`).

1. **Admission и `wait_for_parent_finish`** — без изменений (`scheduler.rs:1512`). Инвариант: интеграция родителя завершается **до** того, как родитель считается settled (шаг 6). Дочерний вызов поэтому всегда стартует с trunk, в котором уже есть работа родителя.
2. **`cwd_lock`** — без изменений в коде: ключом lock'а служит путь (`cwd_lock_for`, `scheduler.rs:168`). У каждого участника свой путь, поэтому lock становится неконкурентным сам собой. Длинный ход (F4) больше никого не блокирует.
3. **prepare/sync** (`src/crew/workspace.rs`, новый):
   - нет worktree → `git worktree add -B zori/<run>/<member> <path> <trunk_head>` под `add_lock` (повторно используются проверки из `Worktrees::prepare`, `src/runner/worktree.rs:227-313`: не symlink, тот же `--git-common-dir`, корень linked checkout);
   - есть → проверяется, что HEAD на своей ветке и дерево чистое. Потом `git merge --ff-only <trunk>`; если FF невозможен, то `git merge --no-edit <trunk>`. Конфликт на этом шаге возможен только после неразрешённого `integration-fix` — тогда ход сам становится fix-ходом (§4.1);
   - создаются симлинки `link_ignored` (только пути, которые `git check-ignore` подтверждает как игнорируемые; иначе ошибка конфигурации);
   - фиксируются `pre_head`, `pre_tree` и снимок `pre_refs` (`for-each-ref`) для атрибуции (§6).
4. **run** — обычный ход `ExecutionCore`. В `# Zori crew context` добавляется блок workspace: путь, ветка, «trunk обновлён до <sha>, включает работу @x, @y». Скилл `zori-crew` получает правила изоляции (§8).
5. **capture** — коммит-осознанный дифф (§6) пишется в `changes.diff`/`diffstat.json`, как сейчас.
6. **turn commit + integrate** — между захватом и `finalize_invocation_outcome` (`scheduler.rs:2021-2024`), то есть до публикации reply/result и до `parent_done.notify_waiters()`:
   - незакоммиченные изменения коммитятся в ветку участника: `git add -A` с исключениями `CAPTURE_GENERATED_RULES` + `commit` от `zori/<member> <zori@localhost>` с сообщением `crew(<member>): <первая строка summary> [<inv-id>]`, `core.hooksPath=/dev/null`, `--no-gpg-sign`;
   - под `Mutex` интеграции run'а, в `.trunk`: `git -c core.attributesFile=<run>/zori-owned/crew.gitattributes merge --no-ff --no-edit zori/<run>/<member>`;
   - успех → `trunk_head` обновлён, в сообщение хода добавляется `integration: {status: integrated, trunk: <sha>}`;
   - конфликт → `merge --abort` в `.trunk`, список файлов, переход в §4.1.
7. **finalize** — без изменений, плюс chip интеграции в сообщении.

### 4.1 Конфликт интеграции

- В worktree участника выполняется `git merge --no-edit <trunk>` и **остаётся в состоянии конфликта** (маркеры + `MERGE_HEAD`). Это контекст для агента, а не мусор.
- Вызов получает `InvocationStatus::Done` и `integration.status = conflict`. Сообщение хода публикуется сразу (работа видна в чате). Но если вызов закрывает `ask`, ask **не** считается отвеченным: его `target_invocation` перенацеливается на fix-вызов. Это то же правило, что для handoff от адресата ask (`crew.md` §6.3 п.3). Спросивший не получит «готово» про изменения, которых нет в trunk.
- Ставится вызов `trigger: integration-fix` для того же участника. Он резюмирует сессию (native resume, путь стабилен), тратит **1 hop** по правилам §6.4 ADR Crew и получает промпт: какие файлы конфликтуют, с чьей работой (`git log --merge`), инструкция «разреши, прогони проверки, закончи ход».
- После fix-хода zori проверяет, что маркеров нет и `MERGE_HEAD` закрыт (иначе закрывает merge сам, если индекс чистый), и снова идёт на шаг 6. После `fix_attempts` неудач, исчерпания бюджета или паузы — системное сообщение оператору с действиями `Resolve myself` (путь worktree), `Discard member changes` (ветка участника → trunk, с архивом как `before-reset/` в Pipeline) и `Retry fix`.
- Пока участник в состоянии конфликта, его очередь обрабатывает только fix-вызов. Это та же модель, что у `WaitingReply` (решение §11.2 п.2).

## 5. Upstream и land

- **Upstream sync.** Перед первым вызовом каждой новой **пользовательской** цепочки zori проверяет, ушла ли `target` вперёд относительно `base_commit`. Если ушла, в `.trunk` выполняется `git merge --no-edit <target>` (обычно FF). При конфликте — системное сообщение, команда продолжает на старом trunk. Это заменяет то, что в F1 агент сделал руками. Скилл запрещает участникам `pull`/`merge` upstream самостоятельно.
- **`zori crew land [--squash|--merge] [-m <msg>]`** (оператор всегда, участник только из `land.members`; HTTP `POST /api/runs/:id/crew/land`):
  1. если вызвал участник посреди хода — сначала его текущее состояние проходит шаг 6 (checkpoint). Release тогда может «влить, тегнуть, запушить» в одном ходе, как в inv-18;
  2. в `.trunk` строится результат: `squash` — `commit-tree <trunk^{tree}> -p <target>` с сообщением и трейлерами `Co-authored-by: zori/<member>` по участникам с момента прошлого land; `merge` — merge-коммит;
  3. обновление `target`: `update-ref refs/heads/<target> <new> <old>` (CAS). Если `target` выгружен в основном checkout, вместо этого там выполняется `git merge --ff-only <new>`. git сам откажет, если это затронет грязные файлы оператора. Тогда land отклоняется с понятной ошибкой, ref не двигается;
  4. `base_commit := new`, trunk FF-ится на `new`.
- Push и tag — обычный git из worktree release (refs общие). Скилл: тегать `target` только после land.

## 6. Коммит-осознанная атрибуция (P0, и для shared-режима тоже)

После хода, кроме `post_tree`, читаются `post_head` и `refs/remotes/*`.

- `foreign_tips = pre_refs ∪ post refs/remotes/* ∪ post refs/tags/*` (всё, что существовало до хода или пришло с fetch);
- `own_commits = git rev-list <post_head> --not <pre_head> <foreign_tips>`;
- `imported = git rev-list <post_head> --not <pre_head> ^<own_commits>`: чужие коммиты, ставшие достижимыми.

Правила:
- `imported` пуст → как сейчас: `diff(pre_tree, post_tree)`.
- `imported` не пуст, own-merge-коммитов нет (случай F1, FF) → база атрибуции = `pre_tree`, к которому 3-way применён upstream (`read-tree -m <pre_head> <pre_tree> <F>` во временном индексе, где F — самый новый импортированный tip). Если тривиальный merge невозможен, `changes.diff` не пишется, а вместо него пишется `upstream.json` (`{imported: [..], own_commits: [..]}`) и флаг `includes_upstream: true` в `diffstat.json`.
- Импортированные коммиты не прикрепляются как `input_artifacts` другим участникам. В чате показывается «подтянул N upstream-коммитов `a..b`».

Тест: агент из fake-harness делает `git merge` уже существующей ветки и правит один файл. В `changes.diff` попадает ровно этот файл, импорт виден в `upstream.json`. Правило `own_commits` (merge чужой ветки + свой коммит → только свои коммиты) проверено на git 2.34 во временном репозитории; шаг `read-tree -m` проверяется этим тестом.

## 7. Сессии и миграция существующих команд

- Путь worktree участника не меняется за всю жизнь участника. Удаление участника (`patch_graph`) архивирует ветку (`zori/<run>/<member>` остаётся) и снимает worktree.
- Переключение существующей команды `shared → worktree` (через Settings или правку flow) разрешено только когда команда idle. Следующий вызов каждого участника получает `fresh_session = true` с `# Recent own history` (механизм уже есть). trunk создаётся от текущего HEAD основного checkout'а. Незакоммиченное в основном checkout'е в trunk **не** попадает: UI показывает это предупреждение до подтверждения.
- Обратное переключение `worktree → shared` требует land или явного отказа от trunk.
- Перезапуск zori: состояние восстанавливается из git и `crew-trunk.json`. Незавершённый merge в `.trunk` (крэш посреди интеграции) → `merge --abort`, интеграция повторяется при Resume. Автопауза по решению §11.2 п.1 остаётся.

## 8. Инварианты и безопасность

1. Zori никогда не пишет в индекс и рабочее дерево основного checkout'а, кроме `land` через `merge --ff-only`. Git сам защищает грязные файлы.
2. Все git-операции zori в worktree идут с `core.hooksPath=/dev/null` и `core.fsmonitor=false` (как L2 в Crew) и чистят унаследованные `GIT_*` (`worktree.rs:931-948`).
3. Интеграция сериализуется одним мьютексом на run. Порядок захвата: member slot → `wait_for_parent` → `cwd_lock` → permits. Мьютекс интеграции берётся только после `drop(cwd_guard)`, поэтому deadlock с `max_parallel` невозможен.
4. Ветка участника двигается только zori (turn commit) или самим агентом внутри своего worktree. Если агент переключил worktree на другую ветку, turn commit делает detached → `zori/<run>/<member>` с родителем = старый tip ветки (как `Checkout::publish`, `worktree.rs:651-714`), а в ход пишется предупреждение.
5. `link_ignored` — только игнорируемые пути. Захват их не видит (D16), в trunk они не попадают.
6. GC: Crew-прогоны по-прежнему исключены (решение §11.2 п.4). Ветки и worktree лежат в пространстве имён D18, так что будущий «Delete crew» сможет их убрать.

Скилл `zori-crew` (новый раздел, только в worktree-режиме): «Ты в своём worktree `<path>` на ветке `<branch>`. Не переключай ветки, не делай `pull`/`merge` upstream, не трогай основной checkout. Твоя работа попадёт к коллегам автоматически в конце хода. Публикация в `main` — только `zori crew land` (если у тебя есть право)».

## 9. Изменения по коду

| Файл | Изменение |
|---|---|
| `src/config.rs` | `CrewConfig.workspace`, `integration`, `land`, `link_ignored`, валидация (§3) |
| `src/crew/diff.rs` | P0: `pre_refs`/`post_head`, `own_commits`/`imported`, `upstream.json`, `includes_upstream` |
| `src/crew/workspace.rs` (новый) | `CrewTrunk` (`ensure`, `integrate`, `sync_upstream`, `land`), `MemberCheckout` (`prepare_sync`, `turn_commit`, `open_conflict`); переиспользует `git()`, `checked`, `capture_exclude_pathspecs`, проверки из `src/runner/worktree.rs` (сделать `pub(crate)`) |
| `src/runner/core.rs` | `WorkspaceStrategy::CrewWorktree { capture, member }` рядом с `CrewShared` |
| `src/crew/scheduler.rs` | шаг 6 перед `finalize_invocation_outcome`; `InvocationTrigger::IntegrationFix`; перенацеливание ask; очередь при конфликте; upstream sync при новой user-цепочке |
| `src/crew/model.rs` | `CrewInvocation.integration: Option<IntegrationRecord>`, `CrewMessage.integration` |
| `src/crew/context.rs`, `skills/zori-crew.md` | блок workspace в контексте, правила изоляции |
| `src/ui/crew.rs`, `src/cli_runtime.rs`, `src/main.rs` | `POST /crew/land`, `GET /crew/trunk` (diffstat trunk↔target), `zori crew land`, scope для участников из `land.members` |
| `web/crew.js` | chip интеграции в сообщении, ветка/ahead на карточке, диалог Land с diffstat, кнопки разрешения конфликта (UX — к `@designer`) |

## 10. Этапы

- **P0 — атрибуция (shared-режим, маленький и независимый).** §6 + тесты. Исправляет F1 уже в v0.8.x.
- **P1 — изоляция без автопочинки.** `crew.workspace: worktree`, trunk, sync, turn commit, integrate, `union_paths`, `link_ignored`, операторский land (squash/merge), контекст и скилл. Конфликт → стоп и действия оператора (без `integration-fix`).
- **P2 — автономные конфликты и land участниками.** `integration-fix` с бюджетом и перенацеливанием ask, checkpoint-land из хода, `land.members`, upstream sync при новой цепочке.
- **P3 — UI и дефолт.** Chips, Land-диалог, trunk diff, переключатель режима с предупреждениями; смена дефолта для новых команд (если оператор согласует).

## 11. Тест-план

- **Rust, реальный git** (по образцу тестов Derby): sync FF и non-FF; turn commit с untracked и бинарными файлами; две параллельные интеграции разных файлов → обе в trunk; одинаковые строки → конфликт, состояние в worktree участника, fix-ход закрывает, ask отвечается только после интеграции; `union_paths` на верхней вставке в `log.md` (фикстура из реальных строк прогона); land FF при чистом основном checkout'е, отказ при грязном пересекающемся файле, CAS-гонка; крэш посреди интеграции → `merge --abort` при загрузке; атрибуция F1 (§6); агент переключил ветку.
- **Сессии:** fake-harness с cwd-привязанным хранилищем проверяет стабильность пути между ходами; переключение режима даёт `fresh_session`.
- **E2E:** `crew.e2e.mjs` — fan-out двух писателей, chip конфликта, Land-диалог.
- **Живой пилот:** повторить сценарий этого прогона (frontend ↔ designer → release) в worktree-режиме плюс один намеренно параллельный fan-out `@frontend @backend` с пересечением в `.omut/brief.md`. Метрики: число fix-ходов, hop'ы на fix, время интеграции, отсутствие изменений в основном checkout'е до land.

## 12. Решения оператора (2026-12-22: все рекомендации приняты)

Итог: новые Crew в git-репозитории — `worktree`, существующие остаются `shared`; land по умолчанию `squash`; land могут оператор и участники из `land.members` (в `zori-dev-team` — `release`); конфликты — автоматический `integration-fix` за 1 hop; union для `.omut/log.md` только внутри интеграции zori (`union_paths`), `.gitattributes` репозитория не меняется; upstream sync — автоматически перед каждой новой пользовательской цепочкой.

Исходные вопросы:


1. **Дефолт для новых Crew в git-репозитории:** `worktree` (рекомендую; существующие команды остаются `shared` до явного переключения) или `shared`?
2. **Режим land по умолчанию:** `squash` одним коммитом с сообщением (рекомендую; так история `main` остаётся как сейчас — один осмысленный коммит на изменение) или `merge` с внутренней историей trunk?
3. **Кто может делать land:** только оператор или ещё участники из `land.members` (рекомендую разрешить `release`; иначе inv-18 «влить, тегнуть, запушить в одном ходе» невозможен)?
4. **Конфликты:** автоматический ход `integration-fix` за 1 hop (рекомендую, P2) или всегда стоп и оператор?
5. **`.omut/log.md`:** union только внутри интеграции zori (`union_paths`, рекомендую) или ещё и `merge=union` в `.gitattributes` репозитория (полезно и людям, но это изменение конвенции omut)?
6. **Upstream sync:** автоматически перед каждой новой пользовательской цепочкой (рекомендую) или только по кнопке?
