import { useRef, useState } from "react";
import {
  Search,
  CalendarDays,
  Folder,
  FileText,
  ChevronRight,
  ChevronDown,
  Plus,
  Clock3,
  RefreshCw,
  EyeOff,
  ExternalLink,
  Trash2,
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
import { Choices, Modal } from "./Common";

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

function Status({ m }: { m: Meeting }) {
  const { recording, merge } = useWorkspace();
  if (m.conflict !== undefined)
    return (
      <button className="danger" onClick={() => merge(m)}>
        Конфликт синхронизации
      </button>
    );
  const label =
    m.id === recording?.id
      ? "Идёт запись"
      : m.unfinished
        ? "Не завершена"
        : m.stage !== undefined && m.stage < 4
          ? "Обработка"
          : "";
  return label ? <span className="tag">{label}</span> : null;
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
    recording,
    calendarBusy,
    refreshCalendar,
    importRecording,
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
  const anchor = useRef<number | null>(null);
  const meetings = library.meetings.filter(
    (m) => !folder || m.folder === folder || (all && searching),
  );
  const results = meetings.flatMap((m) => {
    const hit = search(m, query);
    return hit ? [{ m, hit }] : [];
  });
  function toggle(i: number, range: boolean) {
    const start = range && anchor.current !== null ? anchor.current : i;
    const block = meetings
      .slice(Math.min(start, i), Math.max(start, i) + 1)
      .map((m) => m.id);
    select(
      ids.includes(meetings[i].id)
        ? ids.filter((id) => !block.includes(id))
        : [...new Set([...ids, ...block])],
    );
    if (!range) anchor.current = i;
  }
  function move(to: string) {
    meetings
      .filter((m) => ids.includes(m.id))
      .forEach((m) => save(m, { folder: to }));
    select([]);
    anchor.current = null;
  }
  if (searching)
    return (
      <section className="column">
        <h1>Поиск</h1>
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
  return (
    <section className="column">
      <div className="line">
        <h1 className="grow">{folder || "Встречи"}</h1>
        <button onClick={importRecording}>Импортировать запись…</button>
        <button
          className="outline"
          onClick={() => create(undefined, "", false)}
        >
          <Plus />
          Заметка
        </button>
      </div>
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
                {library.calendar.map((event) => (
                  <article key={event.time + event.title}>
                    <div className="upcoming-meta grow">
                      <small>
                        {event.time}
                        {event.folder ? ` · ${event.folder}` : ""}
                      </small>
                      <strong className="ellipsis">{event.title}</strong>
                    </div>
                    <div className="line">
                      <button
                        disabled={!!recording}
                        className="primary"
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
                        className="icon muted"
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
      {!!ids.length && (
        <div className="line bulk wrap">
          <strong>Выбрано · {ids.length}</strong>
          <Folder />
          <Choices
            label="Переместить"
            value="Переместить"
            options={["Переместить", ...library.folders, ""]}
            change={move}
          />
          <button onClick={() => setNew(true)}>Новая папка</button>
          <button
            className="danger"
            disabled={
              !meetings.some(
                (m) => ids.includes(m.id) && m.id !== recording?.id,
              )
            }
            onClick={() => {
              const selected = meetings.filter(
                (m) => ids.includes(m.id) && m.id !== recording?.id,
              );
              select([]);
              anchor.current = null;
              trashMany(selected);
            }}
          >
            <Trash2 />В корзину
          </button>
          <button
            onClick={() => {
              select([]);
              anchor.current = null;
            }}
          >
            Отмена
          </button>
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
      {meetings.map((m, i) => (
        <div key={m.id}>
          {m.date !== meetings[i - 1]?.date && (
            <h3 className="day">{prettyDate(m.date)}</h3>
          )}
          <div className={"meeting line " + (ids.length ? "selecting" : "")}>
            <label className="selection">
              <FileText />
              <input
                aria-label={"Выбрать " + m.title}
                type="checkbox"
                checked={ids.includes(m.id)}
                onChange={() => {}}
                onClick={(e) => toggle(i, e.shiftKey)}
              />
            </label>
            <button className="grow meetingLink" onClick={() => open(m.id)}>
              <strong className="ellipsis">{m.title}</strong>
              {m.folder && <span className="tag">{m.folder}</span>}
            </button>
            <Status m={m} />
            <small>{Math.ceil(m.duration / 60)} мин</small>
            <small>{m.time}</small>
            <button
              className="icon meeting-trash muted"
              aria-label={"В корзину: " + m.title}
              title="В корзину"
              disabled={recording?.id === m.id}
              onClick={() => trash(m)}
            >
              <Trash2 />
            </button>
          </div>
        </div>
      ))}
    </section>
  );
}
