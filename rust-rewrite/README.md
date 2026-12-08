# Икар: переписывание на Rust

Отдельная папка: старое приложение лежит рядом и не трогается, пока переписывание не догонит его
по спецификации. Здесь — стек, скелет и то, что уже работает.

## Стек

Решение о технологиях для переписывания по `icarus.md`. Здесь — что выбрано, почему и что из этого
следует. Поведение описано в спецификации, здесь его нет.

## Решения

| Слой | Выбор | Почему |
|---|---|---|
| Сервис | Rust: `axum` + `tokio` | Один процесс на все входы, SSE из коробки, tokio-процессы для `docker run` |
| Состояние | PostgreSQL 18 + SeaORM 2 | Конкурентность, `jsonb`, FTS, pgvector, advisory locks, LISTEN/NOTIFY |
| Векторы | `pgvector` 0.8 | Права и данные в одной транзакции: «чужое не видно в поиске» фильтруется в SQL |
| Харнесс | pi, TypeScript, в отдельном Docker-контейнере на разговор | Не переписывается; сервис говорит с ним JSONL по stdio |
| Панель | React 19 + Vite 8 + TypeScript 6 | Зрелая экосистема, ноль риска «умершей библиотеки» |
| UI | Tailwind 4 + shadcn/ui | Компоненты копируются в репозиторий, lock-in нулевой |
| Десктоп | Tauri 2, позже | Тот же бандл в системном webview; отдельного UI не будет |
| Контракт Rust↔TS | `ts-rs` | Типы генерируются из Rust, в CI проверяется, что не разъехались |
| Сборка | `dist/` вшивается в бинарник | Одна поставка, Node в проде не нужен |

Версии зафиксированы в `Cargo.toml` и `web/package.json`; ссылка на них — единственный источник правды.

## ORM и миграции

Выбран **SeaORM 2.0.4 + sea-orm-migration 2.0.4**. Идеал — Django ORM с миграциями, которые
генерируются по коду, но зрелого code-first генератора для Rust нет. SeaORM — SQLAlchemy-стиль:
сущности описываются кодом, миграции остаются версионированными файлами, а не магией. Модели,
колонки и связи при этом типизированы (`DeriveEntityModel` даёт `Model`, `ActiveModel`, `Column`,
`Relation`), запросы идут через них, без ручного SQL. `Migrator` хранит применённые версии в
таблице `seaql_migrations`. Самописный генератор миграций по диффу моделей не делаем: это была бы
своя незрелая магия вместо ORM.

Модели (`crates/icarus/src/entity/`):

- `app_user` — человек: `id`, `external_id` (id из `x-icarus-user-id`, уникальный),
  `display_name`, `role` (`guest`/`user`/`admin`, по умолчанию `guest`), `created_at`.
- `chat` — conversation: `id`, `owner_id` → `app_user` (`ON DELETE CASCADE`),
  `conversation_id` (from `x-icarus-conversation-id`, unique), `pi_session_id` (unique),
  `title`, `unread`, `folder_id` → `chat_folder` (`ON DELETE SET NULL`), `pinned`,
  `created_at`, `updated_at`.
- `chat_folder` — chat folder: `id`, `owner_id` → `app_user` (cascade), `name`, `created_at`.
- `chat_message` — снапшот истории pi: `id bigserial`, `chat_id` → `chat` (`ON DELETE CASCADE`),
  `seq`, `role`, `payload jsonb`, `created_at`, уникальная пара `(chat_id, seq)`. Строки не
  дописываются, а заменяются целиком после каждого хода.
- `pi_instance` — журнал контейнеров pi: `id`, `chat_id` → `chat` (каскад), `user_id` → `app_user`
  (каскад), `container_name` (не уникален: перезапуски), `session_id`, `started_at`,
  `last_active_at`, `stopped_at`, `stop_reason` (`idle`/`limit`/`exited`/`restart`).
- `service_setting` — настройки сервиса: `key` (pk), `value jsonb`, `updated_at`. Дефолты лимитов и
  watchdog засеяны миграцией.

Queries live in `crates/icarus/src/repo.rs`: find or create a user, create a chat, find a chat by
`conversation_id`, list the owner's chats (newest first), update the title and `updated_at`,
pin a chat, move it into a folder, create and list folders, replace the history snapshot,
start/touch/stop a pi instance, read settings.

Миграции накатываются при старте: `db::connect` открывает `DatabaseConnection` и вызывает
`Migrator::up`. Отдельного шага установки нет, повторный запуск ничего не применяет дважды.

Схема рассчитана на пустую базу: baseline-миграции не используют `IF NOT EXISTS` и падают на
конфликте, а не оставляют старые таблицы молча. База от старого каркаса не поддерживается — её
надо пересоздать: `docker compose down -v postgres`, дальше `./script/server` накатит схему с нуля.

Как добавить миграцию:

1. новый файл `crates/icarus/src/migration/mYYYYMMDD_NNNNNN_имя.rs` — имя файла становится
   версией в `seaql_migrations`;
2. в нём `Migration` и `MigrationTrait::up`, схема собирается через `Table::create()` и хелперы
   `schema::*`, а не сырым SQL;
3. добавить `Box::new(...::Migration)` в `Migrator::migrations()` — порядок списка и есть порядок
   накатывания;
4. проверить тестом или запуском: миграция применится к временной базе `#[sqlx::test]`.

## pi в Docker и OpenAI-совместимый API

Прод-запуск pi — только в контейнере: один `docker run` на разговор, фолбэка на запуск pi на хосте
нет. Образ собирается из `docker/pi/Dockerfile` (`node:24-bookworm-slim`, pi ровно из `pi.version`):

```sh
./script/pi-image          # идемпотентно; --force — пересобрать; печатает тег icarus-pi:<версия>
```

`./script/server` собирает образ сам, если его нет, и передаёт сервису `ICARUS_PI_IMAGE`. Если
Docker недоступен или образа нет, `POST /v1/chat/completions` отвечает 503 (`pi_unavailable`), а не
поднимает pi на хосте.

API (`crates/icarus/src/openai.rs`):

- `POST /v1/chat/completions` — stream (`data: {...}` + `data: [DONE]`) и non-stream;
- `GET /v1/models` — модель из конфига.

Разговор определяется только заголовком `x-icarus-conversation-id`; без него (или с пустым) — 400 в
формате OpenAI, без фолбэков на историю или тело. Из `messages` берётся только последняя реплика
пользователя: история живёт в pi. Если реплики нет — 400. Второй запрос, пока идёт ответ, — 409.

Каждый разговор получает стабильный `pi_session_id`. `Pi` (`crates/icarus/src/pi.rs`) — registry
живых контейнеров: первый ход запускает контейнер pi в режиме RPC с `--session-id` и
`--session-dir`, следующие переиспользуют его; умерший контейнер поднимается заново с тем же id.
Рабочий каталог — всегда пустая `<data>/chats/<chat_id>/workspace`, чтобы pi не читал проект;
сессии — `<data>/chats/<chat_id>/sessions`, история переживает рестарт сервиса.

Историю отдаёт расширение `extensions/icarus-history.ts` (в образе —
`/opt/icarus/extensions/icarus-history.ts`): на `agent_before_settle` оно атомарно пишет
`{"sessionId","messages"}` в `$ICARUS_HISTORY_PATH` (`/sessions/history.json`). Сервис читает
хостовый `<data>/chats/<chat_id>/sessions/history.json` после `agent_settled` и одной транзакцией
заменяет снапшот в `chat_message` (удалить старые строки, вставить новые по `seq`) и обновляет
`chat.updated_at`.

Конфиг, кроме `DATABASE_URL` и `ICARUS_ADDR`:

| Переменная | По умолчанию | Что это |
|---|---|---|
| `ICARUS_DATA_DIR` | `./data` | сессии pi, рабочие каталоги чатов |
| `ICARUS_PI_IMAGE` | `icarus-pi:<pi.version>` | образ pi |
| `ICARUS_PI_PROVIDER` | `deepinfra` | провайдер pi; для встроенных — `deepseek` и т.п. |
| `ICARUS_PI_MODEL` | `deepseek-ai/DeepSeek-V4.1-Flash` | модель pi |
| `ICARUS_PI_API_KEY` | не задан | общий override ключа; иначе берётся переменная провайдера |
| `ICARUS_PI_API_KEY_ENV` | `DEEPINFRA_API_KEY` | имя переменной с ключом, которая уходит в контейнер |
| `ICARUS_PI_THINKING` | `off` | thinking level |
| `ICARUS_API_KEY` | не задан | если задан — `/v1` требует `Authorization: Bearer` |
| `ICARUS_CONFIG` | `config.yaml` | YAML-конфиг сервиса; `./script/server` подставляет `config.development.yaml` |

Провайдер по умолчанию — **DeepInfra**, как в старом Икаре: `api.deepinfra.com/v1/openai`,
ключ `DEEPINFRA_API_KEY`, модель `deepseek-ai/DeepSeek-V4.1-Flash`. DeepInfra нет в каталоге pi,
поэтому сервис генерирует `<data>/chats/<chat_id>/agent/models.json` (baseUrl, `openai-completions`,
метаданные модели, `reasoning_effort`) и подставляет `PI_CODING_AGENT_DIR=/agent`. DeepSeek —
встроенный провайдер, для локальной разработки его можно включить явно:

```sh
export ICARUS_PI_PROVIDER=deepseek
export ICARUS_PI_MODEL=deepseek-flash
export ICARUS_PI_API_KEY="$(pi auth print-api-key --provider deepseek)"
```

`ICARUS_PI_API_KEY_ENV` при этом не нужен: для `deepseek` сервис сам берёт
`DEEPSEEK_API_KEY`, для `deepinfra` — `DEEPINFRA_API_KEY`. Явно задавать его стоит только
для незнакомого кастомного провайдера.

`ICARUS_PI` и `ICARUS_PI_EXTENSION` прод больше не читает: host-запуска нет. `./script/pi` остаётся
шагом release-поставки (дерево pi в bundle), а путь к расширению задан в образе.

## Панель и SSO

Пароля у панели нет: вошедшего называет SSO-прокси. nginx с Authelia проверяет сессию и
подставляет `Remote-User`; сервис читает это имя из заголовка `panel.userHeader` (по умолчанию
`Remote-User`) и заводит человека с этим id. Порт сервиса не должен смотреть наружу мимо прокси:
кто дошёл до него напрямую, назовёт себя любым заголовком.

Для локального запуска без прокси `./script/server` подставляет
`ICARUS_CONFIG=config.development.yaml`:

```yaml
panel:
  userHeader: Remote-User
  devUser: trousev
```

`panel.devUser` — кого считать вошедшим, только если заголовка нет вообще. Без заголовка и без
`devUser` панель отвечает 401. В проде используется `config.yaml` без `devUser`.

## Localization

Panel texts live outside the components, in `web/src/locales/<language>.ts`: flat keys
(`nav.newChat`) and `{name}` parameters. `web/src/i18n.ts` provides `t('key', { params })`,
plurals via `Intl.PluralRules`, and size/time formatting for the locale. The language is picked
at load: `?lang=en`, else `navigator.language`, else Russian; the same module sets `<html lang>`
and the tab title.

`LOCALES` holds a single locale for now — Russian, because nothing is translated yet. To add one:

1. copy `web/src/locales/ru.ts` to `web/src/locales/<language>.ts`, translate the values and
   declare `export const en: Messages = { … }` (the type comes from `i18n.ts`);
2. add it to `LOCALES` in `web/src/i18n.ts`.

`Messages` mirrors the Russian keys and plural forms: a missing or extra key does not compile,
`tsc` names it. Plurals are CLDR forms (`one`, `few`, `many`, `other`), and each language needs
its own set: Russian `one`/`few`/`many`, English `one`/`other`.

Server messages (`crates/icarus/src/*.rs`) are not localized: the panel shows them as is.

## Статусы и вложения

`GET /api/chats` отдаёт `unread` (есть неоткрытый ответ) и `working` (в чате идёт ход pi).
`POST /api/chats/{id}/read` снимает непрочитанное. Панель мигает точкой, пока pi работает,
и закрашивает её для неоткрытого ответа.

Файлы: `POST /api/chats/{id}/attachments` (multipart, до 50 МБ), отдача —
`GET /api/attachments/{id}`. Файлы лежат в `<data>/chats/<chat_id>/sessions/uploads`, то есть
внутри смонтированного `/sessions`; картинки уходят в pi как vision-вход, остальным
в prompt добавляется путь вида `/sessions/uploads/<id>`. SVG и прочий активный контент
отдаётся как файл, не inline.

## Folders and pinning

`GET /api/folders` lists the owner's folders alphabetically; `POST /api/folders` with
`{name, chatId?}` creates a folder and moves a chat into it right away. `PATCH /api/chats/{id}`
changes `title`, `pinned` and `folderId` (`null` removes the chat from its folder; a missing
field leaves it alone). `GET /api/chats` includes `pinned` and `folderId`, and the panel groups
chats into "Pinned", folders and "Recent". A chat can be moved through the `⋯` menu or dragged
onto the target section. Moving a chat into a folder unpins it, as in the mockup.

## Docker-тюрьма

Контейнер pi (`crates/icarus/src/container.rs`) запускается так:

- `--read-only`, `--cap-drop ALL`, `--security-opt no-new-privileges`, `--pids-limit 256`;
- `--tmpfs /tmp` и `--tmpfs /home/node` (uid 1000) — единственные writable места вне сессий;
- `-v <data>/chats/<chat_id>/workspace:/workspace:ro` — пустая папка чата только на чтение;
- `-v <data>/chats/<chat_id>/sessions:/sessions` — сессии pi и `history.json`;
- `-v <data>/chats/<chat_id>/agent:/agent` — `models.json` кастомного провайдера и настройки pi;
- `ICARUS_HISTORY_PATH=/sessions/history.json`, `PI_CODING_AGENT_DIR=/agent`; ключ провайдера — в
  переменной из `ICARUS_PI_API_KEY_ENV`;
- `~/.pi` с хоста не монтируется: ключи, MCP и настройки хоста в контейнер не попадают.

Проверить изоляцию (имя контейнера — из `docker ps`, префикс `icarus-pi-`):

```sh
docker inspect <name> --format '{{.HostConfig.ReadonlyRootfs}} {{.HostConfig.CapDrop}} {{.HostConfig.SecurityOpt}}'
docker exec <name> touch /workspace/x     # Read-only file system
docker exec <name> ls -A /workspace       # пусто
```

### Лимиты, idle и watchdog

Настройки лежат в `service_setting` (меняются в базе, API для них нет):

| Ключ | Дефолт | Что это |
|---|---|---|
| `pi.max_instances` | 20 | максимум живых контейнеров всего |
| `pi.max_per_user` | 10 | максимум живых контейнеров на человека |
| `pi.idle_timeout_seconds` | 3600 | сколько секунд без активности живёт контейнер |
| `pi.watchdog_interval_seconds` | 60 | период фоновой проверки |

При запуске нового инстанса и на каждом тике watchdog проверяются лимиты: при превышении
убиваются самые старые по `last_active_at` (LRU), строка получает `stop_reason = 'limit'`.
`last_active_at` обновляется на принятом prompt и после `agent_settled`. Idle-контейнер
(`now - last_active_at >= idle_timeout_seconds`) получает `stop_reason = 'idle'`. Умерший сам
контейнер при следующем ходе или тике получает `stop_reason = 'exited'`; при старте сервиса все
контейнеры `icarus-pi-*` сносятся, а незакрытые строки — `stop_reason = 'restart'`.

Watchdog — фоновая tokio-задача в `App::serve`; на каждом тике она заново читает настройки, поэтому
`pi.idle_timeout_seconds` и `pi.watchdog_interval_seconds` применяются без рестарта. На HTTP-ход
watchdog не запускается.

Поменять настройку:

```sh
docker compose exec postgres psql -U icarus -d icarus \
  -c "UPDATE service_setting SET value='2', updated_at=now() WHERE key='pi.max_instances'"
```

`stop_reason`: `idle` — idle-таймаут, `limit` — вытеснен ради лимита, `exited` — контейнер умер сам,
`restart` — остался от прошлого запуска сервиса.


## Что отвергнуто

- **Leptos / Dioxus** — лучшие Rust-фронтенды, но ядро в 2–3 человека, а 0.9/0.8 ломают API. Для панели
  это лишний риск без выигрыша: Rust уже занят сервисом.
- **Yew** — за квартал 6 коммитов, из них три от dependabot. Мёртв.
- **Sycamore** — один мейнтейнер.
- **askama/maud + htmx** — минимально и надёжно, но чат всё равно остался бы на JS, а админка выиграла бы
  немного. React выбран ради экосистемы (markdown, подсветка, формы, деревья файлов).
- **SQLite** — один писатель, нет `jsonb`-индексов, FTS и векторов в одном месте. Заменён на PostgreSQL.
- **Next.js / SSR** — панель за SSO, SEO нет; Vite SPA проще.
- **Отдельная векторная БД** (Qdrant/Weaviate) — второй источник правды, который надо держать в согласии с
  правами. pgvector этого не требует.

## Следствия

- `compose.yaml` поднимает PostgreSQL для разработки; два скрипта — весь рабочий цикл:
  `./script/update` ставит зависимости, `./script/server` поднимает базу, сервис и Vite.
- Десктоп-режим (Tauri) — либо тонкий клиент к серверу, либо (позже) встроенный PostgreSQL через
  `postgresql_embedded`. Решать при появлении окна.
- Бэкап инсталляции = `pg_dump` + файлы памяти, скиллов и артефактов (они остаются на диске).
- Миграции — `sea-orm-migration`, версионированные файлы; рабочий путь только вперёд, откат =
  восстановление из дампа.
- Планировщик использует advisory lock: пропущенный запуск догоняется ровно один раз.
- Поиск — гибрид: `tsvector` для слов, `pgvector` для смысла, слияние через RRF, права — в `WHERE`.

## Открытые вопросы

- Размерность эмбеддингов: колонка `vector(N)` фиксирует N. Или один провайдер эмбеддингов на
  инсталляцию, или таблица на каждую размерность. Решить вместе с памятью.
- Формат файла конфигурации (TOML) и его минимум: путь к данным, адрес и порт, заголовок SSO,
  `DATABASE_URL`.
- Аутентификация панели: подписанная cookie после SSO-заголовков; API — Bearer-токены в базе (хэш).

## Запуск

Из этой папки — две команды:

```sh
./script/update    # node/pnpm, пакеты панели, крейты
export DEEPINFRA_API_KEY=...   # ключ провайдера по умолчанию (DeepInfra)
./script/server    # образ pi + PostgreSQL + сервис + Vite; Ctrl+C гасит всё
```

`./script/server` вызывает `./script/pi-image`: если образа `icarus-pi:<pi.version>` нет, он
соберётся. Ключ нужен, чтобы pi в контейнере мог звать провайдера; `~/.pi` при этом не монтируется.
Вместо `DEEPINFRA_API_KEY` можно задать `ICARUS_PI_API_KEY` — это общий override.

`./script/server` читает `.env` из `rust-rewrite/`, а если его нет — `../.env` (корень старого
Икара). Уже заданные переменные окружения сильнее файлов; локальный `.env` сильнее корневого.
В `.env` можно положить ключ и выбор провайдера, например для DeepSeek:
`DEEPSEEK_API_KEY=...`, `ICARUS_PI_PROVIDER=deepseek`, `ICARUS_PI_MODEL=deepseek-flash`.

- панель (Vite, живая перезагрузка): `http://127.0.0.1:5173`
- API: `http://127.0.0.1:8080/api/health`
- база: `127.0.0.1:55432` — нарочно не 5432: на стандартном может сидеть PostgreSQL из пакета.
  Порт меняется одной переменной: `ICARUS_PG_PORT=55433 ./script/server`.

Миграции применяются при старте.

Повторный запуск начинается с уборки: `script/server` гасит контейнер прошлого запуска и прибивает
свои же процессы на портах. Чужие процессы не трогает — говорит, кто занял порт.

## Поставка

`./script/bundle` собирает панель и release-бинарник, ставит pi (`./script/pi` → `target/pi`) и
упаковывает всё в `target/bundle/icarus-<версия>-<target>.tar.gz`: обёртку `icarus`, `icarus-bin`,
дерево `pi/` и `extensions/`. Дерево pi остаётся в поставке; прод-запуск при этом идёт не из него,
а из Docker-образа — и там, и там ровно `pi.version` (1.8.0). Для запуска нужен Docker и собранный
образ; Dockerfile лежит в репозитории (`docker/pi/Dockerfile`), версия в нём — из `pi.version`:

```sh
./script/pi-image    # на машине с репозиторием: соберёт icarus-pi:<pi.version>
./icarus
```

## Проверки

```sh
./script/lint    # rustfmt, clippy -D warnings, eslint, tsc
./script/test    # cargo test (нужна база — поднимет сам) и jest
```

Тесты сервиса — интеграционные: `#[sqlx::test(migrations = false)]` создаёт временную базу, дальше
`Migrator::up` накатывает схему SeaORM. pi в тестах — фейковый процесс `tests/fake_pi` (Python 3,
JSONL RPC без сети). Тесты панели — jest + Testing Library, `fetch` в jsdom подменяется вручную.

Одиночный бинарник с панелью внутри: `pnpm -C web build && cargo build --release`.


