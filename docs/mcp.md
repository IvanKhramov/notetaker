# Встречи через MCP

По умолчанию `notetaker mcp` работает по stdio в режиме чтения. В stdout
попадают только сообщения JSON-RPC 2.0, по одному на строку. Поддержаны
initialize, ping, tools/list и tools/call для версий 2024-11-05, 2025-03-26
и 2025-06-18. См. [транспорты MCP](https://modelcontextprotocol.io/specification/2025-06-18/basic/transports).

## Установка навыка

После подключения MCP выполните из корня репозитория одну команду для своего клиента
в Bash или Zsh. Она установит [SKILL.md](../skills/notetaker/SKILL.md) для текущего пользователя.

- Claude Code  `mkdir -p ~/.claude/skills/notetaker && cp skills/notetaker/SKILL.md ~/.claude/skills/notetaker/`
- Codex  `mkdir -p ~/.agents/skills/notetaker && cp skills/notetaker/SKILL.md ~/.agents/skills/notetaker/`
- Cursor  `mkdir -p ~/.cursor/skills/notetaker && cp skills/notetaker/SKILL.md ~/.cursor/skills/notetaker/`

## Границы доступа

Сервер читает библиотеку из `app.toml`, либо из `--library <полный-путь>`:

```text
notetaker.exe mcp --library C:\Users\User\Documents\notetaker
```

Для отдельного проекта запустите `notetaker mcp --scope-folder team --exclude-local`.
Сервер ограничит все инструменты папкой `team` и её подпапками. Можно передать
`folder="team/project"`. Значения `team-secret`, `team/../other` и пустая строка
отклоняются. Если `folder` отсутствует или равен `null`, сохраняется область сервера.
Без `--scope-folder` пустая строка выбирает встречи без папки, а `null` все доступные встречи.
Флаг `--exclude-local` скрывает Local даже при отключённом фильтре приложения.

## Локальный Streamable HTTP

`notetaker mcp --http 127.0.0.1:8765 --scope-folder team` принимает POST
на `http://127.0.0.1:8765/mcp`. Допустим и адрес `[::1]:8765`. Укажите
`--http-token <токен>` или скопируйте сгенерированный при запуске токен из stderr.
Передавайте его в `Authorization: Bearer <токен>`. Не включайте токен в URL.
Используйте `Content-Type: application/json` и `Content-Length` (до 1 МиБ).
Сервер отвечает JSON, для уведомлений возвращает 202. Сессий и SSE нет.
Запросы браузеров с заголовком Origin отклоняются.

## Инструменты

- `list_folders()` возвращает имена папок доступных встреч без настроек и локальных путей.
- `search_meetings(query, limit=10, mode="hybrid")` - hybrid BM25/cosine,
  режимы keyword/semantic/hybrid, id/название/фрагмент/anchor/chunks. limit до 100.
  Без готового semantic-индекса остаётся FTS. См. [поиск](search.md).
- `get_meeting(id)` или `get_meeting(path)` - meta, заметки, конспект,
  транскрипт с подтверждёнными именами. Путь только внутри библиотеки.
- `get_meeting_analytics(id, folder?)` или `get_meeting_analytics(path, folder?)`
  возвращает `analytics` и `chapters` без LLM и записи на диск. Действуют те же
  ограничения папки и режима Local, что и для `get_meeting`.
  Время речи встречи учитывает одновременную речь один раз. Доли спикеров
  считаются от суммы их времени речи. Вопросы считаются по знакам `?`,
  наложения по началу речи во время чужой реплики. Это не оценка намерений спикера.
  Каждая глава содержит `index` (с единицы), `title`, `start_ms`, `end_ms`,
  `summary` (фрагмент транскрипта), `speakers` и `speaker_count`. Границы определяются
  по закладкам, таймкодам и ключевым словам заголовков конспекта.
  Длинные промежутки делятся на части по десять минут.
- `search_transcripts(query, meeting_id?, folder?, speaker?, limit=20, context=false)`
  ищет подстроку без учёта регистра, до 100 результатов. Фильтр спикера принимает
  имя или ID. Ответ содержит ID, название и дату встречи, спикера, текст,
  `start_ms`, `end_ms`, `timestamp` в формате `[MM:SS]` и смещение реплики.
  При `context=true` добавляются соседние реплики `previous` и `next`.
- Для конспекта без транскрипта используйте `get_meeting(id, include_transcript=false)`.
  Любой из параметров `segment_offset` (с нуля), `segment_limit` (по умолчанию 100,
  до 500), `from_ms`, `to_ms` включает выдачу `segments`, `total_segments` и `has_more`.
  Сначала отбираются реплики с началом в интервале [from_ms, to_ms), затем применяется
  смещение. Поле `transcript` содержит текст выбранной страницы. `max_chars`
  ограничивает отдельно конспект, заметки, текст транскрипта и суммарный текст реплик.
- `get_speaker_timeline(meeting)` - статистика спикеров и реплики с таймингами;
  UUID или путь внутри библиотеки.
- `list_tasks(status, owner)` - задачи из конспектов; `open`, `completed` или `all`,
  фильтр ответственного и общая политика Local. Подробности: [задачи](tasks.md).
- `list_recent(n=10)` - последние доступные встречи, до 100.
- `list_people()` и `get_person(person)` - люди, их встречи и задачи.
- `get_series(meeting)` - встречи одной серии по UUID или пути встречи.
- `get_related_meetings(id, limit=5)` или `get_related_meetings(path, limit=5)`
  возвращает от 0 до `limit` похожих встреч без исходной. Допустимый лимит от 1 до 20.
  В каждой строке есть `id`, `title`, `started_at`, `folder`, оценка сходства
  `score` до 1 и причины `reasons`. Учитываются серия, общие спикеры, папка
  и слова в названии, конспекте и заметках. Чем выше оценка, тем ближе встреча.
- `topic_timeline(query, folder?, limit=20)` ищет подстроку без учёта регистра
  в конспекте, заметках, репликах и названии. Возвращает первые `limit` встреч
  в хронологическом порядке (лимит от 1 до 50). Для каждой встречи указаны
  `meeting_id`, `title`, `started_at`, `folder`, фрагмент `excerpt` и общее
  число совпадений `match_count`. Например, `topic_timeline(query="перенос релиза", folder="team")`.
  Оба инструмента работают локально без LLM и индекса. Ограничения папки и Local
  применяются до подсчёта совпадений и оценки сходства.
- `get_digest(start?, end?, prev?, person?, series?)` - дайджест доступных
  источников без LLM и записи на диск. Сохранённые `.digests` не читаются.
  Параметры и ограничения: [люди, серии и дайджест](people.md).

Только при запуске с `--allow-safe-writes` доступны `rename_meeting(id, title)`,
`set_speaker_names(id, mappings)` (например, `{"s1":"Анна"}`) и
`add_vocabulary_terms(terms)` (массив строк). Термины добавляются в словарь
выбранной папки, а при отсутствии папки и серверного ограничения в словарь
библиотеки. Удаление данных через MCP недоступно.

Перед поиском обновляется пересоздаваемый
SQLite-индекс в `.notetaker` или локальном каталоге общей библиотеки. Голосовые отпечатки, аудио и URL подписок
инструментам не доступны. Контент встречи может содержать персональные данные;
подключайте сервер только к доверенным клиентам.

Настройка «MCP: не отдавать Local-встречи» включена по умолчанию
(`mcp_exclude_local = true`). Она применяется ко всем инструментам,
включая прямой id/path, до выдачи данных и до ограничения числа результатов.
Режим берётся из текущего `meta.yaml`, а не из индекса. Сервер перечитывает настройку
при каждом вызове. Нельзя запросить выключение фильтра аргументом инструмента.

## Путь к программе

При стандартной установке в Windows это `%LOCALAPPDATA%\Programs\notetaker\notetaker.exe`.
В конфигурации укажите полный путь с вашим именем пользователя. На macOS
используйте `/Applications/notetaker.app/Contents/MacOS/notetaker`.

## Claude Code

```powershell
claude mcp add notetaker -- "$env:LOCALAPPDATA\Programs\notetaker\notetaker.exe" mcp
```

Либо добавьте `--library` после `mcp`. См.
[документацию Claude Code](https://code.claude.com/docs/en/mcp).

## Codex

В `~/.codex/config.toml` (Windows: `%USERPROFILE%\.codex\config.toml`):

```toml
[mcp_servers.notetaker]
command = 'C:\Users\User\AppData\Local\Programs\notetaker\notetaker.exe'
args = ['mcp']
```

С отдельной библиотекой:
`args = ['mcp', '--library', 'C:\Users\User\Documents\notetaker']`.
Синтаксис соответствует [официальной документации Codex MCP](https://developers.openai.com/codex/mcp/).

## Встроенный чат

«Спросить» ищет до шести встреч через hybrid BM25/cosine, убирая частые
русские и английские слова из FTS-запроса. «Спросить про эту встречу» использует её заметки, конспект и
транскрипт. Длинный контекст сжимается map/reduce с ограничением контекста
выбранной модели. Ответ поступает потоково; кнопки [N] с названием и датой
открывают встречи-источники. Семантические источники сохраняют якоря строк или реплик.

Начиная с версии 0.43.0 история чата сохраняется на диске.
Если любой источник или история содержат
Local-данные, запрос полностью идёт локальному провайдеру; без корректного
локального провайдера чат отказывает до создания облачного клиента.

Настройки «Модели по сценариям» отдельно задают провайдер и модель для конспекта
и чата. Пустые поля наследуют прежние Local/Hybrid defaults. Для Local облачный
сценарий заменяется локальным default и его моделью; явный CLI `--provider`
для конспекта по-прежнему проверяется на совместимость с режимом встречи.
Пример дополнительной секции LLM `config.toml`:

```toml
[scenarios.summary]
provider = "ollama"
model = "qwen3:8b"

[scenarios.chat]
provider = "flant"
model = "claude-sonnet-4-6"
```

Указанные provider id должны существовать в `[[providers]]`.
Отмена CLI останавливает дочерний процесс; HTTP-запрос завершается по ответу
или существующему таймауту провайдера, после чего отменённый ответ отбрасывается.
