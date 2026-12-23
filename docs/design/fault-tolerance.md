# ADR: Отказоустойчивость — классификация отказов, передача работы другому агенту, ремонт Skipped-нод

- Статус: **принято к реализации** (2026-12-23, `@architect`, crew `zori-dev-team`); дефолты из §9 — рекомендации, оператор может переопределить
- Опирается на: D3 (отказ скипает зависимые ветки), D9 (watchdog), D12 (операции над нодами, «без авто stale-каскада»), `rerun mode: continue` (v0.7.5, `TrackedRun::continue_claimed`, `src/runner/run.rs:993`)

## 0. Коротко

Три изменения, которые вместе дают «упала нода → работа продолжается без перезапуска графа»:

1. **Классификация отказа.** Watchdog отличает квоту и аккаунт провайдера от сетевого сбоя, таймаута, ошибки конфигурации и конфликта патчей. Повтор на том же harness выполняется только там, где у него есть шанс. Класс и причина пишутся в попытку и видны везде.
2. **Failover — передача упавшей ноды другому агенту.** Используется существующий handoff-continue: workspace сохраняется, сессия свежая. Добавляется бриф v2 с явной причиной остановки, историей попыток и состоянием workspace. Решение «кому передать» принимается автоматически, через карточку в Inbox или не принимается вовсе — по политике `failover`. Пока решение открыто, зависимые ноды **ждут, а не скипаются**.
3. **Ремонт Skipped-нод на месте.** Skipped-ноду можно править (бриф, модель, зависимости), можно запустить «без упавшей зависимости» с явным placeholder'ом. После починки блокера нода сама возвращается в очередь: она ни разу не выполнялась, поэтому stale-результата, который надо защищать, у неё нет.

## 1. Что показали реальные прогоны

Данные: все `zori-runs/*/manifest.json` на хосте (79 прогонов), скрипт по атрибутам попыток.

| | число |
|---|---|
| попыток всего (done/failed/waiting/skipped/stopped) | 378 / 121 / 58 / 38 / 23 |
| задач с ≥1 failed-попыткой | 52 → итог: 22 done, 22 failed, 6 skipped, 2 stopped |
| **failed-попыток из-за квоты или аккаунта провайдера** | **63 из 121 (52%)**, в 28 задачах |
| из них повтор на том же harness сразу после такого же отказа | **20** (чистая потеря: квота сбрасывается через часы) |
| задачи с квотным отказом, оставшиеся failed / дошедшие до done | 14 / 7 |
| `exited with code N` без диагностики | 19 |
| `/srv/dev is not inside a Git repository` (конфиг) | 12 |
| таймауты / «model ended its turn without a response» / content flagged / Coddy step limit | 4 / 2 / 2 / 3 |
| patch-conflict | 2 |
| skipped-попыток (зависимость не завершилась) | 38 |

Тексты квотных ошибок — реальный корпус для фикстур:
- codex `You’ve hit your usage limit…` ×32;
- `Usage limit reached for N hour. Your limit will reset at …` ×8;
- `Weekly/Monthly Limit Exhausted…` ×6;
- agy `Third-party quota reached…` ×6 и `N-hour third-party usage limit reached…` ×4;
- claude `This organization can't receive replies…` ×4 и `…disabled Claude subscription access…` ×3.

Выводы:
- **R1.** Сегодня любой неуспех — это `Verdict::Retry` (`src/watchdog.rs:187-197`), повтор с нуля на той же паре. Для половины реальных отказов этот повтор гарантированно бесполезен, и именно эти задачи чаще всего так и остаются failed. Лечится классом отказа и передачей другому агенту, а не ретраями.
- **R2.** Ручной путь «continue на другой паре» существует (34 prompt'а с `# Zori continuation handoff`). Но бриф говорит только «ended `failed`» и прикладывает хвост stderr. Причину агент реконструирует сам, а о частичных изменениях в workspace узнаёт, только если сам их найдёт.
- **R3.** Пока оператор решает, что делать с упавшей нодой, её потребители уже получили `Skipped` (`run.rs:785-793`). Починка producer'а переводит их в `Stale` (`stale_descendants(include_skipped)`, `run.rs:252`), и дальше нужен ручной Rerun stale.
- **R4.** Skipped-ноду нельзя поправить. `update-node` разрешён только для `pending` (`graph.rs:127-197`). `unwire` запрещён, если бриф цитирует `${steps.<dep>…}` (`graph.rs:322`). Потребитель, который цитирует упавшую ноду, оказывается в тупике: ни отвязать, ни отредактировать.

## 2. Классификация отказа

Новый тип `FailureClass` (`src/watchdog.rs`) и запись `FailureInfo { class, summary, retry_after: Option<u64>, harness, model }`. Определяется по `exit_code`, `timed_out`, тексту ошибки потока и stderr через таблицу шаблонов на каждый harness (регистронезависимо). Нераспознанное попадает в `crash` — это поведение сегодняшнего дня.

| класс | признаки (примеры) | повтор на той же паре | failover |
|---|---|---|---|
| `provider_quota` | usage/weekly/monthly limit, `insufficient_quota`, `429` + reset, third-party quota | **нет** | да |
| `provider_account` | org can't receive replies, subscription disabled, auth/login required | **нет** | да |
| `content_policy` | flagged for possible … risk | нет | да (другое семейство моделей) |
| `transient` | connection lost/reset, stream disconnected, 5xx / «Unexpected server error» | да (как сейчас) | после исчерпания `retry` |
| `timeout` | `timed_out` | да | после исчерпания `retry` |
| `incomplete` | empty/clipped после nudges, Coddy step limit / unfinished summary, ACP «ended its turn without a response» | nudge как сейчас | да |
| `crash` | ненулевой exit без распознанной причины | да | после исчерпания `retry` |
| `config` | driver-error: spawn/No such file, не git-репозиторий, нерезолвленный `${inputs}` | нет | **нет**: нужен оператор |
| `workspace` | patch-conflict | нет | **нет**: нужен оператор |
| `stopped` | оператор | — | — |

- `retry_after` разбирается из «will reset at …» и «resets in N hours», когда это возможно. Значение показывается в UI. Отложенный повтор по таймеру — вне этого ADR, §10.
- `FailureInfo` пишется в `AttemptRecord.details` (manifest), в `meta.json`, в `node.metrics.last_failure` и в журнал событий. Старые прогоны без поля читаются как `null`.
- Тесты — табличные, на реальных строках из §1, по каждому harness.

## 3. Бриф передачи v2

`handoff_context` (`run.rs:1038`) получает новые секции. Существующие (pair, output, stderr, transcript, пути) остаются.

```
# Zori continuation handoff
This node previously ran as `codex·gpt-6.3-astra` and stopped: provider quota exhausted
(“You’ve hit your usage limit… resets 18:00 UTC”). It now continues as `claude·sonnet` in the SAME workspace.

## Why the previous agent stopped
- class: provider_quota — the agent was cut off by the provider, not by a problem in the task
- attempts: r0 codex·gpt-6.3-astra failed (provider_quota, 4m12s); r1 … (skipped same-pair retry: quota)

## Workspace state at handoff
- base: <commit>; uncommitted changes vs. the post-dependency tree: 3 files, +120/−8
  M src/foo.rs · A src/bar.rs · M tests/foo.rs   (up to 40 paths)
- these are the previous agent's partial edits — review and keep what is correct

## What to do
<class-specific guidance: quota/account → continue the same task; incomplete → finish and report; content_policy → rephrase the approach>
```

- Состояние workspace берётся из `Checkout` (diffstat против `post_deps_tree`) для worktree и `git status --short` для `flow`-режима. Вне Git секция пропускается.
- Бриф v2 используется и для ручного continue, и для автоматического failover.

## 4. Failover: политика и механика

### 4.1 Конфигурация

```yaml
failover:                  # уровень flow (дефолт) и task (переопределение)
  mode: ask                # off | ask | auto   (дефолт: ask)
  to:                      # кандидаты по порядку; harness[/model]
    - claude/sonnet
    - opencode/zai-coding-plan/glm-5.1
  max_handoffs: 2          # на ноду за прогон
  on: [provider_quota, provider_account, content_policy, incomplete, transient, timeout, crash]
```

- Без `to` кандидаты берутся из Fleet: модели других harness'ов, чем упавший. Сначала пары, уже использованные в этом прогоне, затем остальные в порядке Fleet. В `auto` без явного `to` failover **не** срабатывает (§9 п.3): автоматически запускать модель, которую оператор не назвал, не надо.
- Кандидат наследует `permission_mode`, `skills`, `args` и `env` задачи. Флаги, специфичные для harness'а (`args`, которые не распознаются новым CLI), отбрасываются по тем же правилам, что в ручном continue. Пара проверяется валидацией `update-node` (harness установлен, принимает model).
- `config`/`workspace` никогда не вызывают failover. Для `transient`/`timeout`/`crash` failover начинается только после исчерпания `watchdog.retry`.

### 4.2 Состояние ноды во время решения

- Нода **не** становится `Failed`, пока failover возможен. Она переходит в `Waiting` и освобождает слот `max_parallel`, как при `ASK:`. Потребители ждут, а не скипаются: это закрывает R3 на корню.
- `ask`: создаётся `PendingAction { kind: "failover", node, failure, candidates, attempts }` — то же хранилище и та же Inbox-механика, что у `review-escalation`. Действия: «Передать → <кандидат>» (по одному на кандидата, плюс «другая пара из Fleet»), «Повторить на той же паре» (например, квота сбросилась) и «Оставить failed». Доступны в UI, через API `POST /api/runs/:id/actions/:aid/approve {candidate}` / `reject` и CLI `zori runs approve|reject`.
- `auto`: решение принимается сразу — первый подходящий кандидат. Вызов идёт через `continue_claimed` с брифом v2. В транскрипте пишется system-turn «zori: provider_quota on codex·… → handing off to claude·…».
- `watchdog.unattended: true` + `ask` ведут себя как `auto`, если есть явный `to`, иначе как `off`.
- `ask_timeout_secs` (если задан) распространяется на failover-решение, по истечении нода получает `Failed`.
- Исчерпаны кандидаты или `max_handoffs` → `Failed`, дальше обычный D3.
- Перезапуск zori: открытое failover-решение сохраняется. Нода загружается в `Waiting` с действием в Inbox, потребители остаются `Pending`. Это исключение из правила «нетерминальное → Stale» в `load_run`: решения ещё не было, и его не надо терять.
- `max_handoffs` и каждая передача — это новая попытка (`r<N>`) с полной провенансом. В `manifest` пишется `handoff_from: {harness, model, class}`.

### 4.3 Что не меняется

- Ручной `rerun mode: continue|restart` остаётся. Continue получает бриф v2.
- Derby-судья и compare-ноды при failover используют уже существующую логику замороженного dossier'а (handoff continue судьи).
- Crew: в этом ADR члену Crew достаётся только классификация (класс в системном сообщении об ошибке и в уведомлении спросившему). Смена пары члена через `update-node` уже работает. Авто-failover в Crew — §10.

## 5. Ремонт Skipped-нод без перезапуска графа

1. **Авто-возврат.** Когда блокер становится `Done` (rerun, continue, failover), его **Skipped**-потомки переходят в `Pending` и заново попадают в обычную admission. Если у ноды остался другой блокер, scheduler снова её скипнет. `Done`-потомки по-прежнему получают `Stale`: D12 «без авто stale-каскада» для уже выполненной работы не меняется. Затрагивается `stale_descendants(include_skipped)` (`run.rs:252`) и вызывающие его места.
2. **Правка Skipped-ноды.** `update-node` принимает `skipped` наравне с `pending`, ведь нода ни разу не исполнялась. Для `skipped` дополнительно разрешено **сужать** `depends_on` (удалять зависимости, добавлять нельзя). Удаление зависимости и правка брифа, который её цитировал, проходят одной атомарной операцией, и тупик R4 исчезает. Валидация та же: ссылки `${steps.*}` только на оставшиеся зависимости. После успешной правки нода переходит в `Pending`.
3. **«Запустить без …».** `POST /api/runs/:id/unblock {node, without: [dep…]}` (и `zori node unblock <run> <node> --without <dep>`) задаёт рантайм-оверрайд `allow_missing: [dep]` на ребро потребителя. Такая зависимость считается завершённой с placeholder'ом `missing_output(dep)` (`prompt.rs`). Её патч не применяется. Нода → `Pending`. Оверрайд пишется в run-owned `<run>/flow.yml` как поле задачи `allow_missing: [dep]`, которое можно задать и в YAML — консьюмер-сайд аналог `optional` producer'а. Работает только для зависимостей в терминальном не-`Done` статусе.
4. Run, который уже завершился (`completed`/`failed`), при любом из этих действий возвращается в работу. Механизм тот же, что у rerun.

## 6. UI (спек — `@designer`, реализация — `@frontend`)

### 6.1 Статус, карточка узла и Inbox

Источник решения — `snap.pending_actions` с `kind: "failover"`, `status: "pending"` и `node`, равным id узла в `waiting`. Статус в данных остаётся `waiting`. Для failover показываем текст **Waiting for failover**, значок передачи и лавандовый акцент действия. Открытый вопрос продолжает показывать амберный **Waiting for answer**, ASK и поле ответа. В failover-блоке вместо композера видны варианты восстановления. Обычный **Stop node** остаётся в заголовке узла.

| Где | Desktop | Phone |
| --- | --- | --- |
| Канвас и список | Статус **Waiting for failover**, короткая метка класса и компактное **Review failover**, открывающее NodePanel. Пара на карточке остаётся упавшей до одобрения. | Тот же статус и класс в карточке графа или строке списка. Тап по карточке открывает узел с решением. |
| NodePanel | Полноширинный блок **Choose how to continue** над транскриптом. Логи и настройки остаются доступны, просмотр решения открывает вкладку Chat. | Тот же блок над транскриптом, в прокручиваемой области узла. Длинные списки и причины прокручиваются вместе с областью, кнопки не заслоняют логи. |
| Inbox | Отдельная карточка **Failover · {node}**, под ней имя запуска, исходная пара, диагностика и все действия. **Open node** открывает транскрипт. | Та же карточка и действия, кнопки в столбец. **Open node** использует обычный переход в узел с возможностью вернуться в Inbox. |

Действие учитывается как один элемент Inbox. Канвас и список показывают сжатую сводку, а Inbox и NodePanel используют единый блок решения и состояние отправки. В Polaris это скруглённая на 14 px рамка, 12 px внутренних полей и 8 px между действиями. Кнопки от 34 px на desktop, с переносом по строкам, и от 44 px на phone, во всю ширину. Длинные идентификаторы модели и текст причины переносятся. Лавандовый акцент общей рамки отличает карточку решения, красный акцент остаётся для Failed и подтверждения отказа.

### 6.2 Диагностика

- Заголовок называет узел и упавшую пару из `failure.harness/model`. Для пары без модели показываем harness и **Default model**. Из `failure.class` делаем короткую метку и ниже показываем `failure.summary` как текст. Метки классов: **Quota**, **Provider account**, **Content policy**, **Configuration**, **Workspace**, **Timeout**, **Transient**, **Crash**, **Incomplete**, **Stopped**. Неизвестное значение показываем текстом. При отсутствии структурированных полей у старого запуска сохраняем обычную карточку ошибки с диагностикой из stderr.
- В блоке решения видны **Attempts {attempts}** и **Handoffs {handoffs}/{max_handoffs}**. Attempts — все записанные попытки узла. Handoffs — уже одобренные смены пары. Для терминальных узлов берём класс и причину из `metrics.last_failure`, счётчик передач из `metrics.handoffs`, лимит показываем, когда известна эффективная политика.
- При наличии `failure.retry_after` показываем **Expected provider reset {date/time}** с локальной датой и часовым поясом, после указанного времени — **Expected reset time has passed**. Это справочная отметка от провайдера. Отдельно при положительном `ask_timeout_secs` показываем **Decision expires {date/time}** из `created_at + ask_timeout_secs`. Истечение срока подтверждает сервер. При нуле строку срока скрываем.

### 6.3 Действия

Под выбором пары коротко объясняем **Starts a fresh session using the existing workspace and artifacts.** Для Inbox и NodePanel действуют одинаковые кнопки.

| Действие | Поведение |
| --- | --- |
| **Continue on {harness} · {model}** | Отдельная кнопка на каждого кандидата в порядке сервера, одинаковый визуальный вес. Один клик явно передаёт `{candidate: ...}` в approve. Сохраняем исходное значение кандидата. Для подписи делим строку только по первому `/`. |
| **Choose another pair…** | Fleet Picker с поиском по harness/model. Desktop — диалог, phone — нижняя панель с прокручиваемым списком и фиксированным подтверждением. Предлагаем точные сохранённые Fleet-пары агентских harness, поддерживающих модель, кроме упавшей пары и уже показанных кандидатов. Другая модель того же harness подходит. При пустом результате объясняем причину в пикере. Выбор строки заполняет превью пары, **Continue on {pair}** отправляет approve с явным `candidate`. Cancel и Escape возвращают фокус на открывшую кнопку. |
| **Retry same pair** | Показываем только при `same_pair_retry === true`. Отправляем `{resolution: "retry_same_pair"}`, без candidate. Создаётся новая сессия, счётчик handoffs остаётся прежним. Кнопка доступна по флагу сервера, в том числе у ещё не наступившего reset. |
| **Leave failed…** | Вторичная кнопка открывает подтверждение с именем узла и объяснением, что зависимые узлы могут перейти в Skipped. **Leave failed** вызывает reject, **Cancel** возвращает к выбору. |

Approve и reject идут на `/api/runs/:id/actions/:aid/approve|reject`. Все кнопки решения, включая подтверждение пикера, блокируются на время запроса по ключу run/action. Показываем **Applying decision…** и не отправляем повтор при обновлении UI. При успехе ждём актуального compact SSE-кадра и убираем действие после закрытия. Legacy `state` из ответа не применяем поверх потока. При 400 с неверной парой сохраняем выбор, показываем причину рядом с кнопкой и даём выбрать заново. При 409 либо 400 с отсутствующим action сверяем текущее состояние и сообщаем **Decision already resolved** только после подтверждения. При 403, 5xx или сетевой ошибке показываем ошибку, обновляем состояние при неопределённом исходе и вновь включаем выбор, если решение всё ещё открыто. Уход на другой run сбрасывает локальный пикер, закрытие карточки возвращает фокус в заголовок узла либо Inbox.

### 6.4 Ожидание потребителей и переходы

Пока решение открыто, потребители сохраняют **Pending**. На канвасе, в списке и в NodePanel дополняем статус строкой **Waiting for failover on {producer}**. Для нескольких блокеров показываем имена в деталях узла, в компактной карточке — первое имя и число остальных. Выводим открытого failover-блокера по цепочке активных `depends_on` через Pending-узлы, учитывая `allow_missing` и уже удовлетворённые зависимости. Это пояснение причины; источник статуса, готовности и каскада — сервер.

| Событие | Что видит оператор |
| --- | --- |
| Одобрена пара или same-pair retry | Карточка решения исчезает из Inbox и NodePanel. Узел с тем же id переходит в **Queued** или **Running** на паре из свежего кадра, транскрипт поясняет продолжение. Потребители остаются Pending, пока планировщик ждёт результат. |
| Leave failed / срок решения истёк | Узел становится **Failed**. По `metrics.verdict` показываем **Failover declined** (`failover-rejected`) или **Failover decision expired** (`failover-timeout`). Обычный каскад D3 переводит зависимые ветви в **Skipped** согласно правилам зависимостей. |
| Stop node / Stop run | Решение закрывается как cancelled, узел получает **Stopped**. При Stop node обязательные потребители могут перейти в Skipped. При Stop run показываем фактические статусы остановки и пропуска из потока. |
| Reload / рестарт с открытым решением | Снова видны **Waiting for failover**, действие в Inbox и Pending потребители. При повторном failover рендерим новое действие с обновлёнными счётчиками и кандидатами. |

### 6.5 Терминальные узлы и политика

- Failed › Settings/Brief на обеих платформах — **Continue on another pair…**, превью класса и причины, Fleet Picker и явное подтверждение. В этом состоянии подтверждение использует существующий `rerun mode: "continue"` с выбранной парой. Это отдельный вход для терминального узла.
- Skipped › Settings/Brief показывает причину, когда известна блокирующая ветвь, например **Skipped because impl failed · Quota**. Для допустимых прямых блокеров доступны **Run without {dep}…** (подтверждение объясняет отсутствие вывода и патча, затем `POST /api/runs/:id/unblock` с `{node, without: [dep]}`) и удаление зависимости в редакторе Brief. Удаление и связанные правки ссылок, Brief и `allow_missing` сохраняются вместе через `update-node`, с исходным порядком оставшихся `depends_on`. Подсказка **Will return to Pending when dependencies are repaired** отражает §5. При повторном блокере интерфейс отображает действительный статус из потока.
- В **Run configuration › Failover** на desktop и в настройках запуска на phone показываем эффективный mode, упорядоченный список кандидатов и max handoffs. В черновике Pipeline доступны **Ask / Auto / Off**, добавление, удаление и изменение порядка Fleet-пар и ввод целого лимита от 0. Порядок важен для Auto. Ask без списка использует Fleet, Auto без списка показывает пояснение, что автоматического выбора не будет. Черновик сохраняет корневой `failover` через штатные Save/Run. Для уже запущенного run доступна сводка политики, правка применяется при следующем запуске из черновика. Сохраняем импортированные значения кандидатов и task overrides.

### 6.6 Приёмка F4

1. На desktop и phone открыть ASK и отдельный failover, проверить разные статусы, действия, метку класса, два времени и счётчики. Проверить старый Failed без `last_failure` и длинную модель с `/` внутри id.
2. Проверить каждый кандидат, дополнительную Fleet-пару и оба значения `same_pair_retry`. В запросе указан выбранный вариант. Двойное нажатие и переход между Inbox и NodePanel во время запроса не создают второго решения.
3. На цепочке A → B → C проверить Pending потребителей, approve → Queued/Running той же A, reject/timeout → Failed и каскад Skipped, Stop node → Stopped и серверный каскад. Открытое решение переживает reload. Ошибка и конфликт не подменяют настоящий статус.
4. На телефоне проверить длинный список, прокрутку, 44 px цели, отмену и подтверждение Fleet Picker. На desktop проверить Tab, Enter и Escape. Проверить ручной continue из Failed, ремонт Skipped и сохранение политики черновика.

## 7. Изменения по коду (ориентир)

| файл | изменение |
|---|---|
| `src/watchdog.rs` | `FailureClass`, `FailureInfo`, `classify(attempt, harness, stderr, stream_error)`, политика retry по классу |
| `src/runner/run.rs` | использование класса в цикле попыток; failover-ветка (Waiting + action или auto-continue); бриф v2 в `handoff_context`; авто-возврат Skipped; unblock/allow_missing в `blocker_names`/`dependency_outputs`/`collect_patch_deps` |
| `src/runner/orchestration.rs` / `src/state.rs` | `PendingActionKind::Failover`, approve/reject; сериализация; восстановление после рестарта |
| `src/runner/graph.rs` | `update-node` для `skipped` с сужением `depends_on`; `allow_missing` |
| `src/config.rs` | `Failover` (flow/task), `Task.allow_missing`; валидация кандидатов |
| `src/artifacts.rs` | `failure`, `handoff_from` в `AttemptRecord.details` |
| `src/ui/control.rs`, `src/ui/router.rs`, `src/cli_runtime.rs`, `src/main.rs` | `POST /unblock`, approve с `candidate`, `zori node unblock` |
| `web/*` | §6 |
| `docs/supervision.md`, `docs/flows.md`, `docs/console.md`, `skills/zori-config.md` | новые поля и поведение |

## 8. Этапы и тест-план

- **F1 — классификация (backend).** `FailureClass` + политика retry + запись в manifest/metrics + бриф v2 для ручного continue. Табличные тесты на корпусе §1. Тест: квотный отказ не ретраится на той же паре (было: r1 с тем же отказом).
- **F2 — ремонт Skipped (backend).** Авто-возврат, `update-node` для skipped с сужением зависимостей, `unblock`/`allow_missing`. Тесты:
  - A fail → B, C skipped (транзитивно) → починка A → B, C done без Rerun stale;
  - B цитирует `${steps.A.output}` → правка брифа и удаление зависимости одной операцией;
  - unblock даёт placeholder, патч A не применяется;
  - Done-потомки по-прежнему Stale.
- **F3 — failover (backend).** Конфиг, Waiting + `PendingAction::Failover`, `auto`/`ask`/`off`, unattended, `max_handoffs`, рестарт с открытым решением. Тесты на fake-harness, который печатает реальную квотную строку:
  - потребители не скипаются, пока решение открыто;
  - `auto` передаёт в первого кандидата, workspace сохранён, бриф содержит класс и diffstat;
  - исчерпание кандидатов → Failed → D3.
- **F4 — UI (designer → frontend).** §6, unit + e2e (`web/*.e2e.mjs`).
- **F5 — QA (qa).** Сквозная проверка F1–F4, плюс живой прогон: одна нода на harness с исчерпанной квотой (или fake), failover на реальный второй harness.
- Документация: в каждом этапе по CONTRIBUTING (supervision, flows, console, zori-config skill).

## 9. Дефолты (рекомендации, принятые для старта; оператор может переопределить)

1. `failover.mode` по умолчанию — **`ask`**: ничего не запускается без клика, но нода ждёт решения вместо немедленного `Failed`. Для существующих flow без блока `failover` это меняет поведение: квотный отказ даёт карточку в Inbox вместо мгновенного каскада Skipped. Альтернатива — `off` по умолчанию.
2. Авто-возврат Skipped → Pending при починке блокера **включён** (Done → Stale как раньше).
3. `auto` без явного `to` **не** выбирает модель из Fleet сам: только `ask` предлагает Fleet-кандидатов.
4. `max_handoffs: 2`.

## 10. Вне этого ADR

- Отложенный автоповтор по `retry_after` (подождать сброса квоты и повторить на той же паре).
- Авто-failover членов Crew и handoff члена другому члену при отказе.
- Health-score пар во Fleet: «эта пара сегодня трижды упала по квоте» → понижение при выборе кандидатов и в Planner.
