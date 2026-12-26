import { useEffect, useRef, useState } from "react";
import {
  Search,
  CalendarDays,
  Folder,
  FolderPlus,
  FileText,
  AudioLines,
  Upload,
  ChevronRight,
  ChevronDown,
  Plus,
  Clock3,
  RefreshCw,
  EyeOff,
  ExternalLink,
  Trash2,
  X,
} from "lucide-react";
import { useWorkspace } from "../context";
import {
  briefItems,
  clock,
  prettyDate,
  search,
  type Meeting,
  type Appointment,
} from "../model";
import { Modal } from "./Common";

export function Brief({
  event,
  close,
}: {
  event: Appointment;
  close: () => void;
}) {
  const { library, create, open } = useWorkspace();
  const previous = library.meetings.find(
    (m) =>
      (m.seriesId === event.series || m.series === event.series) &&
      (m.summary || m.notes),
  );
  const items = previous ? briefItems(previous) : [];
  const [selected, set] = useState<number[]>([]);
  return (
    <Modal title="Подготовиться" drawer close={close}>
      <h3>{event.title}</h3>
      {previous && (
        <button
          onClick={() => {
            close();
            open(previous.id);
          }}
        >
          <Clock3 />
          Прошлая встреча · {prettyDate(previous.date)}
        </button>
      )}
      <h3>Решения и открытые задачи</h3>
      {!items.length && <p>Нет открытых вопросов.</p>}
      {items.map((s, i) => (
        <label className="item" key={i}>
          <input
            type="checkbox"
            checked={selected.includes(i)}
            onChange={(e) =>
              set(
                e.target.checked
                  ? [...selected, i]
                  : selected.filter((n) => n !== i),
              )
            }
          />
          {s.replace("- [ ] ", "")}
        </label>
      ))}
      <button
        className="primary"
        disabled={!selected.length}
        onClick={() => {
          create(
            event,
            items.filter((_, i) => selected.includes(i)).join("\n\n"),
            false,
          );
          close();
        }}
      >
        Вставить в заметки ({selected.length})
      </button>
    </Modal>
  );
}

export function FolderForm({
  submit,
  close,
}: {
  submit: (s: string) => void;
  close: () => void;
}) {
  const { library } = useWorkspace();
  const [name, set] = useState("");
  const invalid = !name.trim() || library.folders.includes(name.trim());
  return (
    <Modal title="Новая папка" close={close}>
      <form
        className="line"
        onSubmit={(e) => {
          e.preventDefault();
          if (!invalid) {
            submit(name.trim());
            close();
          }
        }}
      >
        <input
          className="grow"
          placeholder="Название папки"
          aria-label="Название папки"
          value={name}
          onChange={(e) => set(e.target.value)}
        />
        <button disabled={invalid} className="primary">
          Создать
        </button>
      </form>
    </Modal>
  );
}

function Status({ m, live }: { m: Meeting; live: boolean }) {
  const label = live
    ? "Идёт запись"
    : m.unfinished
      ? "Не завершена"
      : m.stage !== undefined && m.stage < 4
        ? "Обработка"
        : "";
  return label ? (
    <span className={live ? "tag green" : "tag"}>{label}</span>
  ) : null;
}

export function LibraryHeading() {
  const { folder, importRecording, create } = useWorkspace();
  return (
    <>
      <h1 className="grow ellipsis" title={folder}>
        {folder || "Встречи"}
      </h1>
      <div className="line library-actions">
        <button className="outline" onClick={importRecording}>
          <Upload />
          Импортировать запись…
        </button>
        <button
          className="outline"
          onClick={() => create(undefined, "", false)}
        >
          <Plus />
          Заметка
        </button>
      </div>
    </>
  );
}

function meetingPreview(m: Meeting) {
  for (const text of [m.summary, m.notes]) {
    for (const [line] of text.matchAll(/[^\r\n]+/g)) {
      if (/^\s*(#|!\[)/.test(line)) continue;
      const snippet = line
        .replace(/^\s*(?:[-+*>]+|\d+\.)?\s*(?:\[[ xX]\])?\s*/, "")
        .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
        .replace(/\*+/g, "")
        .trim();
      if (snippet && snippet !== m.title) return snippet;
    }
  }
  return m.people.join(", ");
}

export function LibraryView() {
  const {
    library,
    folder,
    page,
    open,
    create,
    prepare,
    save,
    addFolder,
    trash,
    trashMany,
    merge,
    recording,
    calendarBusy,
    refreshCalendar,
    ignoreCalendarEvent,
  } = useWorkspace();
  const searching = page === "Поиск";
  const [query, setQuery] = useState("");
  const [all, setAll] = useState(!folder);
  const [ids, select] = useState<string[]>([]);
  const [newFolder, setNew] = useState(false);
  const [calendarCollapsed, setCalendarCollapsed] = useState(() => {
    try {
      return localStorage.getItem("notetaker.calendar.collapsed") === "1";
    } catch {
      return false;
    }
  });
  function toggleCalendar() {
    setCalendarCollapsed((v) => {
      const next = !v;
      try {
        localStorage.setItem("notetaker.calendar.collapsed", next ? "1" : "0");
      } catch {
        // Ignore storage errors.
      }
      return next;
    });
  }
  const anchor = useRef<string | undefined>(undefined);
  function clearSelection() {
    select([]);
    anchor.current = undefined;
  }
  useEffect(() => {
    if (!ids.length) return;
    function cancel(e: KeyboardEvent) {
      if (
        e.key !== "Escape" ||
        e.defaultPrevented ||
        e.isComposing ||
        document.querySelector("dialog[open]")
      )
        return;
      e.preventDefault();
      clearSelection();
    }
    document.addEventListener("keydown", cancel);
    return () => document.removeEventListener("keydown", cancel);
  }, [ids.length]);
  const filtered = library.meetings.filter(
    (m) => !folder || m.folder === folder || (all && searching),
  );
  const byDate = new Map<string, Meeting[]>();
  for (const m of filtered) {
    const group = byDate.get(m.date);
    if (group) group.push(m);
    else byDate.set(m.date, [m]);
  }
  // Shift-selection follows the visible order, including imported meetings.
  const meetings = [...byDate.values()].flat();
  function toggle(i: number, range: boolean) {
    const previous = range
      ? meetings.findIndex((m) => m.id === anchor.current)
      : -1;
    const start = previous < 0 ? i : previous;
    const block = meetings
      .slice(Math.min(start, i), Math.max(start, i) + 1)
      .map((m) => m.id);
    select(
      ids.includes(meetings[i].id)
        ? ids.filter((id) => !block.includes(id))
        : [...new Set([...ids, ...block])],
    );
    if (previous < 0) anchor.current = meetings[i].id;
  }
  function move(to: string) {
    meetings
      .filter((m) => ids.includes(m.id))
      .forEach((m) => save(m, { folder: to }));
    clearSelection();
  }
  if (searching) {
    const results = filtered.flatMap((m) => {
      const hit = search(m, query);
      return hit ? [{ m, hit }] : [];
    });
    return (
      <section className="column">
        <label className="search line">
          <Search />
          <input
            autoFocus
            type="search"
            aria-label="Поиск по встречам"
            placeholder="Название, заметки или слова из разговора"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <div className="line">
          <span className="grow muted" role="status">
            Найдено встреч · {results.length}
          </span>
          {folder && (
            <button aria-pressed={!all} onClick={() => setAll(false)}>
              Папка · {folder}
            </button>
          )}
          <button aria-pressed={all} onClick={() => setAll(true)}>
            Вся библиотека
          </button>
        </div>
        {!results.length && (
          <p>
            Совпадений нет.{" "}
            {!all && (
              <button onClick={() => setAll(true)}>
                Искать во всей библиотеке
              </button>
            )}
          </p>
        )}
        {results.map(({ m, hit }) => (
          <button
            key={m.id}
            className="result"
            onClick={() => open(m.id, hit.segment?.id)}
          >
            <span className="line">
              <strong className="grow ellipsis">{m.title}</strong>
              <span className="tag">{hit.source}</span>
              <small>{hit.segment ? clock(hit.segment.seconds) : m.time}</small>
            </span>
            <span className="ellipsis muted">
              {hit.before}
              {hit.match && <mark>{hit.match}</mark>}
              {hit.after}
            </span>
          </button>
        ))}
      </section>
    );
  }
  return (
    <section className="column library">
      {!folder &&
        library.preferences.calendar &&
        library.calendar.length > 0 && (
          <div className="calendar-strip">
            <div className="line calendar-head">
              <button
                className="section"
                aria-expanded={!calendarCollapsed}
                onClick={toggleCalendar}
              >
                {calendarCollapsed ? <ChevronRight /> : <ChevronDown />}
                <CalendarDays />
                Ближайшие встречи
                {calendarCollapsed && (
                  <span className="badge">{library.calendar.length}</span>
                )}
              </button>
              <span className="grow" />
              {refreshCalendar && (
                <button
                  aria-label="Обновить календарь"
                  title="Обновить календарь"
                  disabled={calendarBusy}
                  onClick={refreshCalendar}
                >
                  <RefreshCw className={calendarBusy ? "spin" : ""} />
                </button>
              )}
            </div>
            {!calendarCollapsed && (
              <div className="upcoming">
                {library.calendar.map((event, index) => (
                  <article key={event.time + event.title}>
                    <small className="event-time">{event.time}</small>
                    <div className="upcoming-meta grow">
                      <strong title={event.title}>{event.title}</strong>
                      {event.folder && (
                        <span className="tag">{event.folder}</span>
                      )}
                    </div>
                    <div className="line event-actions">
                      <button
                        disabled={!!recording}
                        className={
                          index === 0
                            ? "event-record next"
                            : "event-record outline"
                        }
                        aria-label={`Записать «${event.title}»`}
                        title="Начать запись этой встречи (не открывая ссылку звонка)"
                        onClick={() => create(event, "", true, false)}
                      >
                        Записать
                      </button>
                      {event.url && (
                        <button
                          disabled={!!recording}
                          aria-label={`Войти и записать «${event.title}»`}
                          title="Открыть ссылку звонка и начать запись"
                          onClick={() => create(event, "", true, true)}
                        >
                          <ExternalLink />
                          Войти
                        </button>
                      )}
                      <button onClick={() => prepare(event)}>
                        Подготовиться
                        <ChevronRight />
                      </button>
                      <button
                        className="icon muted event-ignore"
                        aria-label={`Не записывать «${event.title}»`}
                        title="Не записывать эту встречу (скрыть из календаря)"
                        onClick={() => ignoreCalendarEvent(event.title)}
                      >
                        <EyeOff />
                      </button>
                    </div>
                  </article>
                ))}
              </div>
            )}
          </div>
        )}
      {newFolder && (
        <FolderForm
          submit={(s) => {
            addFolder(s);
            move(s);
          }}
          close={() => setNew(false)}
        />
      )}
      {!meetings.length && <p className="muted">Здесь пока нет встреч.</p>}
      {[...byDate].map(([date, rows]) => (
        <section key={date}>
          <h3 className="day">{prettyDate(date)}</h3>
          <div className="day-card">
            {rows.map((m) => {
              const snippet = meetingPreview(m);
              const live = recording?.id === m.id;
              return (
                <div
                  key={m.id}
                  className={"meeting line " + (ids.length ? "selecting" : "")}
                >
                  <label className="selection">
                    <span
                      className={live ? "meeting-icon live" : "meeting-icon"}
                    >
                      {live ? <AudioLines /> : <FileText />}
                    </span>
                    <input
                      aria-label={"Выбрать " + m.title}
                      type="checkbox"
                      checked={ids.includes(m.id)}
                      onChange={() => {}}
                      onClick={(e) => toggle(meetings.indexOf(m), e.shiftKey)}
                    />
                  </label>
                  <button
                    className="grow meetingLink"
                    aria-description={snippet || undefined}
                    onClick={(e) =>
                      ids.length
                        ? toggle(meetings.indexOf(m), e.shiftKey)
                        : open(m.id)
                    }
                  >
                    <span className="line meeting-title">
                      <strong className="ellipsis" title={m.title}>
                        {m.title}
                      </strong>
                      {m.folder && <span className="tag">{m.folder}</span>}
                      {m.conflict === undefined && <Status m={m} live={live} />}
                    </span>
                    {snippet && (
                      <span
                        className="ellipsis muted preview"
                        aria-hidden="true"
                      >
                        {snippet}
                      </span>
                    )}
                  </button>
                  {m.conflict !== undefined && (
                    <button className="danger" onClick={() => merge(m)}>
                      Конфликт синхронизации
                    </button>
                  )}
                  <small className="duration">
                    {Math.ceil(m.duration / 60)} мин
                  </small>
                  <small className="meeting-time">{m.time}</small>
                  <button
                    className="icon meeting-trash muted"
                    aria-label={"В корзину: " + m.title}
                    title="В корзину"
                    disabled={live}
                    onClick={() => trash(m)}
                  >
                    <Trash2 />
                  </button>
                </div>
              );
            })}
          </div>
        </section>
      ))}
      {!!ids.length && (
        <div
          className="batch-bar line wrap"
          role="group"
          aria-label="Действия с выбранными встречами"
        >
          <strong role="status" aria-label={`Выбрано: ${ids.length}`}>
            Выбрано · {ids.length}
          </strong>
          <label className="batch-folder line">
            <Folder />
            <select
              aria-label="Переместить в папку"
              value=""
              onChange={(e) =>
                move(library.folders[e.target.selectedIndex - 1] ?? "")
              }
            >
              <option disabled value="">
                Переместить в папку…
              </option>
              {library.folders.map((folder) => (
                <option key={folder} value={folder}>
                  {folder}
                </option>
              ))}
              <option>Без папки</option>
            </select>
          </label>
          <button
            className="batch-new"
            title="Новая папка"
            onClick={() => setNew(true)}
          >
            <FolderPlus />
            Новая папка
          </button>
          <button
            className="danger"
            disabled={!ids.some((id) => id !== recording?.id)}
            onClick={() => {
              trashMany(meetings.filter((m) => ids.includes(m.id)));
              clearSelection();
            }}
          >
            <Trash2 />В корзину
          </button>
          <button
            className="batch-cancel muted"
            title="Снять выбор (Esc)"
            onClick={clearSelection}
          >
            <X />
            Отмена
          </button>
        </div>
      )}
    </section>
  );
}
