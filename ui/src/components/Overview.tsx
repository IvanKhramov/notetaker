import { useEffect, useEffectEvent, useState } from "react";
import { ArrowUpRight, Copy, Folder, Plus, Search, Users } from "lucide-react";
import "../styles/studio-settings.css";
import "../styles/relations.css";
import {
  inTopicFolder,
  scheduleRelationRead,
  topicPattern,
  topicTimeline,
  type TopicMention,
} from "../api/relations";
import { useWorkspace } from "../context";
import { day, prettyDate, writeTask, type Task } from "../model";
import { Choices, Prose } from "./Common";

export function Tasks() {
  const { tasks, library, open, save } = useWorkspace();
  const [title, set] = useState("");
  const [id, source] = useState(library.meetings[0]?.id);
  const [filter, setFilter] = useState("Все");
  const [search, setSearch] = useState("");
  const query = search.trim().toLowerCase();
  const matching = tasks.filter((t) =>
    [t.title, t.owner].some((s) => s.toLowerCase().includes(query)),
  );
  const completed = matching.filter((t) => t.done).length;
  const visible = matching.filter(
    (t) => filter === "Все" || t.done === (filter === "Выполненные"),
  );
  function update(t: Task, patch: Partial<Task>) {
    const m = library.meetings.find((m) => m.id === t.meeting)!;
    if (patch.done !== undefined) {
      const lines = m.summary.split("\n");
      lines[t.line] = lines[t.line].replace(
        /\[[xX ]\]/,
        patch.done ? "[x]" : "[ ]",
      );
      save(m, { summary: lines.join("\n") });
      return;
    }
    save(m, { summary: writeTask(m.summary, { ...t, ...patch }) });
  }
  const groups = [
    "Просрочено",
    "Сегодня",
    "На неделе",
    "Позже",
    "Без срока",
    "Выполнено",
  ];
  const group = (t: Task) =>
    t.done
      ? 5
      : !t.due
        ? 4
        : t.due < day()
          ? 0
          : t.due === day()
            ? 1
            : t.due <= day(7)
              ? 2
              : 3;
  return (
    <section className="column">
      <div className="task-overview">
        <div className="line wrap">
          <div className="segmented" role="group" aria-label="Статус задачи">
            {["Все", "Открытые", "Выполненные"].map((label) => (
              <button
                key={label}
                aria-pressed={filter === label}
                onClick={() => setFilter(label)}
              >
                {label}
              </button>
            ))}
          </div>
          <label className="studio-search grow">
            <Search />
            <input
              type="search"
              aria-label="Поиск по задаче или ответственному"
              placeholder="Задача или ответственный"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
          </label>
        </div>
        <div className="line">
          <progress
            className="grow"
            aria-label="Выполнение задач"
            value={completed}
            max={matching.length || 1}
          />
          <small>
            Выполнено {completed} из {matching.length}
          </small>
        </div>
      </div>
      <form
        className="line wrap day-card task-form"
        onSubmit={(e) => {
          e.preventDefault();
          if (id && title.trim()) {
            update(
              {
                meeting: id,
                line: -1,
                title: title.trim(),
                due: day(),
                owner: library.preferences.name,
                done: false,
              },
              {},
            );
            set("");
            setFilter("Все");
            setSearch("");
          }
        }}
      >
        <input
          className="grow"
          aria-label="Новая задача"
          placeholder="Что нужно сделать?"
          value={title}
          onChange={(e) => set(e.target.value)}
        />
        <select
          aria-label="Встреча задачи"
          value={id}
          onChange={(e) => source(e.target.value)}
        >
          {library.meetings.map((m) => (
            <option value={m.id} key={m.id}>
              {m.title}
            </option>
          ))}
        </select>
        <button className="primary" disabled={!id || !title.trim()}>
          <Plus />
          Добавить
        </button>
      </form>
      {groups.map((label, i) => {
        const rows = visible.filter((t) => group(t) === i);
        if (!rows.length) return null;
        return (
          <section key={label}>
            <h3 className={i === 0 ? "day danger" : "day"}>{label}</h3>
            <div className="day-card">
              {rows.map((t) => (
                <div className="task item" key={t.meeting + ":" + t.line}>
                  <input
                    type="checkbox"
                    aria-label={t.title}
                    checked={t.done}
                    onChange={() => update(t, { done: !t.done })}
                  />
                  <input
                    className="grow"
                    aria-label="Название задачи"
                    defaultValue={t.title}
                    onBlur={(e) => {
                      if (e.target.value.trim() && t.title !== e.target.value)
                        update(t, { title: e.target.value });
                    }}
                  />
                  <input
                    aria-label="Ответственный"
                    placeholder="Кто"
                    defaultValue={t.owner}
                    onBlur={(e) => {
                      if (e.target.value !== t.owner)
                        update(t, { owner: e.target.value });
                    }}
                  />
                  <input
                    type="date"
                    aria-label="Срок"
                    value={t.due}
                    onChange={(e) => update(t, { due: e.target.value })}
                  />
                  <button
                    aria-label="Открыть источник"
                    title="Открыть источник"
                    onClick={() => open(t.meeting)}
                  >
                    <ArrowUpRight />
                  </button>
                </div>
              ))}
            </div>
          </section>
        );
      })}
      {!tasks.length && (
        <p>Задач пока нет. Добавьте первую в конспект встречи.</p>
      )}
      {!!tasks.length && !visible.length && (
        <div className="line wrap">
          <p className="muted">Нет задач по выбранным условиям.</p>
          <button
            onClick={() => {
              setFilter("Все");
              setSearch("");
            }}
          >
            Сбросить фильтры
          </button>
        </div>
      )}
    </section>
  );
}
export function People({ name }: { name: string }) {
  const { library, open, person, tasks } = useWorkspace();
  const meetings = new Map<string, typeof library.meetings>();
  for (const meeting of library.meetings) {
    for (const p of new Set(meeting.people)) {
      if (!meetings.has(p)) meetings.set(p, []);
      meetings.get(p)!.push(meeting);
    }
  }
  const people = [...meetings.keys()];
  const firstNames = new Map<string, string>();
  for (const p of people) {
    const first = p.split(" ")[0];
    firstNames.set(first, firstNames.has(first) ? "" : p);
  }
  const counts = new Map<string, number>();
  for (const task of tasks) {
    if (task.done) continue;
    const owner = meetings.has(task.owner)
      ? task.owner
      : firstNames.get(task.owner);
    if (owner) counts.set(owner, (counts.get(owner) ?? 0) + 1);
  }
  function profile(p: string) {
    return (
      <>
        <span className="avatar" aria-hidden="true">
          {p
            .trim()
            .split(/\s+/)
            .slice(0, 2)
            .map((part) => part[0])
            .join("")
            .toUpperCase()}
        </span>
        <span className="grow">{p}</span>
        <small>Встреч · {meetings.get(p)?.length ?? 0}</small>
        <span className={counts.has(p) ? "tag studio-accent" : "tag"}>
          Открытых задач · {counts.get(p) ?? 0}
        </span>
      </>
    );
  }
  return (
    <section className="column">
      {name ? (
        <>
          <button onClick={() => person("")}>← Все участники</button>
          <div className="day-card detail">
            <h2 className="line wrap person-profile">{profile(name)}</h2>
            {meetings.get(name)?.map((m) => (
              <button className="item" key={m.id} onClick={() => open(m.id)}>
                {m.title}
                <small>{prettyDate(m.date)}</small>
              </button>
            ))}
          </div>
        </>
      ) : !people.length ? (
        <p className="muted">Пока нет участников встреч.</p>
      ) : (
        <div className="day-card">
          {people.map((p) => (
            <button
              className="item wrap person-profile"
              key={p}
              onClick={() => person(p)}
            >
              {profile(p)}
            </button>
          ))}
        </div>
      )}
    </section>
  );
}
export function Series() {
  const { library, open, prepare } = useWorkspace();
  const series = [
    ...new Set(library.meetings.map((m) => m.series).filter(Boolean)),
  ];
  return (
    <section className="column">
      {!series.length && <p className="muted">Пока нет серий встреч.</p>}
      {series.map((s) => {
        if (!s) return null;
        const meetings = library.meetings.filter((m) => m.series === s);
        return (
          <article key={s} className="day-card series-card">
            <div className="line wrap">
              <span className="avatar">
                <Users />
              </span>
              <h3 className="grow">{s}</h3>
              <span className="tag">Встреч · {meetings.length}</span>
              <button
                onClick={() =>
                  prepare({
                    series: meetings[0].seriesId ?? s,
                    title: s,
                    time: "",
                    folder: meetings[0].folder,
                  })
                }
              >
                Подготовиться
              </button>
            </div>
            {meetings.map((m) => (
              <button className="item" key={m.id} onClick={() => open(m.id)}>
                {m.title}
                <small>{prettyDate(m.date)}</small>
              </button>
            ))}
          </article>
        );
      })}
    </section>
  );
}
export function Digest() {
  const [timeline, showTimeline] = useState(false);
  return (
    <section className="column">
      <div
        className="segmented digest-mode"
        role="group"
        aria-label="Обзор встреч"
      >
        <button aria-pressed={!timeline} onClick={() => showTimeline(false)}>
          Дайджест
        </button>
        <button aria-pressed={timeline} onClick={() => showTimeline(true)}>
          Хронология темы
        </button>
      </div>
      <div hidden={timeline}>
        <DigestReport />
      </div>
      {timeline && <TopicTimeline />}
    </section>
  );
}

function highlight(excerpt: string, query: string) {
  if (!query) return excerpt;
  const pattern = topicPattern(query.replace(/\s+/g, " "));
  // The service flattens Markdown to one line. Keep the matching section
  // without exposing the next heading and its unrelated tasks.
  const section = excerpt
    .split(/(?:^|\s)#{1,6}\s+/)
    .find((part) => part.search(pattern) >= 0);
  if (section) excerpt = section.trim();
  const parts = [];
  let from = 0;
  for (const match of excerpt.matchAll(pattern)) {
    parts.push(
      excerpt.slice(from, match.index),
      <mark key={match.index}>{match[0]}</mark>,
    );
    from = match.index + match[0].length;
  }
  return [...parts, excerpt.slice(from)];
}

const plurals = new Intl.PluralRules("ru");
function matchCount(n: number) {
  const form = plurals.select(n);
  return (
    n +
    " " +
    (form === "one"
      ? "совпадение"
      : form === "few"
        ? "совпадения"
        : "совпадений")
  );
}

function TopicTimeline() {
  const { library, open, notify, waitForSaves } = useWorkspace();
  const [search, setSearch] = useState("");
  const [folder, setFolder] = useState("");
  const [rows, setRows] = useState<TopicMention[]>();
  const [failure, setFailure] = useState("");
  const query = search.trim();
  const saved = useEffectEvent(waitForSaves);
  const read = useEffectEvent(() =>
    topicTimeline(library.meetings, query, folder || null),
  );
  useEffect(() => {
    setRows(undefined);
    setFailure("");
    if (!query) return;
    return scheduleRelationRead(saved, read, setRows, (e) =>
      setFailure(String(e)),
    );
  }, [library.meetings.length, query, folder]);

  function openMention(row: TopicMention) {
    const targetFolder = row.folder ?? "";
    if (
      !inTopicFolder(targetFolder, folder || null) ||
      !library.meetings.some(
        (m) => m.id === row.meeting_id && m.folder === targetFolder,
      )
    ) {
      notify("Встреча не найдена в указанной папке. Обновите поиск.");
      return;
    }
    open(row.meeting_id);
  }

  return (
    <section className="topic-timeline">
      <div className="line wrap topic-filters">
        <label className="studio-search">
          <Search />
          <input
            type="search"
            aria-label="Поиск по теме"
            placeholder="Введите тему, решение или клиента…"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
        </label>
        <select
          aria-label="Папка хронологии"
          value={folder}
          onChange={(e) => setFolder(e.target.value)}
        >
          <option value="">Все папки</option>
          {library.folders.map((name) => (
            <option key={name}>{name}</option>
          ))}
        </select>
      </div>
      {failure ? (
        <p role="alert" className="danger">
          {failure}
        </p>
      ) : !query || !rows?.length ? (
        <p className="muted" role="status">
          {!query
            ? "Ищите в названиях, конспектах, заметках и транскриптах встреч."
            : rows
              ? "Совпадений не найдено."
              : "Ищу встречи…"}
        </p>
      ) : (
        <ol aria-label="Упоминания темы">
          {rows.map((row) => (
            <li key={row.meeting_id}>
              <time dateTime={row.started_at}>
                {prettyDate(day(0, new Date(row.started_at)))}
              </time>
              <div className="topic-entry">
                <div className="line wrap">
                  <button onClick={() => openMention(row)}>
                    {row.title}
                    <ArrowUpRight />
                  </button>
                  {row.folder && (
                    <span className="relation-folder">
                      <Folder />
                      {row.folder}
                    </span>
                  )}
                  <span className="topic-count">
                    {matchCount(row.match_count)}
                  </span>
                </div>
                <p>{highlight(row.excerpt, query)}</p>
              </div>
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}

function DigestReport() {
  const { library, copy, api, error } = useWorkspace();
  const [start, from] = useState(day(-7)),
    [end, to] = useState(day()),
    [folder, choose] = useState("");
  const [result, set] = useState<{ stamp: string; text: string }>();
  const [building, setBuilding] = useState(false);
  const stamp = [start, end, folder || "Вся библиотека"].join(" · ");
  const meetings = library.meetings.filter(
    (m) => m.date >= start && m.date <= end && (!folder || m.folder === folder),
  );
  const stale = result && stamp !== result.stamp;
  function build() {
    if (api.digest) {
      setBuilding(true);
      api
        .digest(start, end, folder)
        .then((text) => set({ stamp, text }))
        .catch(error)
        .finally(() => setBuilding(false));
    } else
      set({
        stamp,
        text: meetings
          .map(
            (m) =>
              "## " +
              m.title +
              "\n\n" +
              (m.summary || m.notes).replace(/^#{1,2} /gm, "### "),
          )
          .join("\n\n"),
      });
  }
  return (
    <>
      <section className="settings-card">
        <h3>Период и папка</h3>
        <div className="line wrap">
          <label>
            С{" "}
            <input
              aria-label="С"
              type="date"
              value={start}
              onChange={(e) => from(e.target.value)}
            />
          </label>
          <label>
            По{" "}
            <input
              aria-label="По"
              type="date"
              value={end}
              onChange={(e) => to(e.target.value)}
            />
          </label>
          <Choices
            label="Фильтр папки"
            value={folder || "Вся библиотека"}
            options={["Вся библиотека", ...library.folders]}
            change={(s) => choose(s === "Вся библиотека" ? "" : s)}
          />
        </div>
        <div className="line">
          <p className="grow">Встреч · {meetings.length}</p>
          <button
            disabled={building || !meetings.length || !start || !end}
            className="primary"
            onClick={build}
          >
            {building ? "Собираю…" : "Сформировать"}
          </button>
        </div>
      </section>
      {result && (
        <section className="settings-card detail digest-result">
          {stale && (
            <p role="alert" className="danger">
              Фильтры изменились. Обновите дайджест.
            </p>
          )}
          <div className="line wrap">
            <header className="grow">
              <h3>Итоги встреч</h3>
              <small>{result.stamp}</small>
            </header>
            <button
              className="outline"
              aria-label="Копировать"
              title="Копировать весь дайджест"
              disabled={stale || building || !result.text}
              onClick={() => copy(result.text)}
            >
              <Copy />
              Копировать всё
            </button>
          </div>
          <Prose text={result.text} />
        </section>
      )}
    </>
  );
}
