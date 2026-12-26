import { useState } from "react";
import { ArrowUpRight, Copy, Plus, Users } from "lucide-react";
import { useWorkspace } from "../context";
import { day, prettyDate, writeTask, type Task } from "../model";
import { Choices, Prose } from "./Common";

export function Tasks() {
  const { tasks, library, open, save } = useWorkspace();
  const [title, set] = useState("");
  const [id, source] = useState(library.meetings[0]?.id);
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
        const rows = tasks.filter((t) => group(t) === i);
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
    </section>
  );
}
export function People({ name }: { name: string }) {
  const { library, open, person, tasks } = useWorkspace();
  const people = [...new Set(library.meetings.flatMap((m) => m.people))];
  const related = library.meetings.filter((m) => m.people.includes(name));
  return (
    <section className="column">
      {name ? (
        <>
          <button onClick={() => person("")}>← Все участники</button>
          <div className="day-card detail">
            <h2>{name}</h2>
            <p>
              Встреч · {related.length} · Открытых задач ·{" "}
              {
                tasks.filter((t) => !t.done && t.owner === name.split(" ")[0])
                  .length
              }
            </p>
            {related.map((m) => (
              <button className="item" key={m.id} onClick={() => open(m.id)}>
                {m.title}
                <small>{prettyDate(m.date)}</small>
              </button>
            ))}
          </div>
        </>
      ) : (
        <div className="day-card">
          {people.map((p) => (
            <button className="item" key={p} onClick={() => person(p)}>
              <span className="avatar">{p[0]}</span>
              {p}
            </button>
          ))}
        </div>
      )}
    </section>
  );
}
export function Series() {
  const { library, open, prepare } = useWorkspace();
  const series = [...new Set(library.meetings.map((m) => m.series))];
  return (
    <section className="column">
      {series.map((s) => {
        if (!s) return null;
        const meetings = library.meetings.filter((m) => m.series === s);
        return (
          <article key={s} className="day-card series-card">
            <div className="line wrap">
              <Users />
              <h3 className="grow">
                {s} · {meetings.length}
              </h3>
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
  const { library, copy, api, error } = useWorkspace();
  const [start, from] = useState(day(-7)),
    [end, to] = useState(day()),
    [folder, choose] = useState("");
  const [result, set] = useState<{ stamp: string; text: string }>();
  const stamp = [start, end, folder || "Вся библиотека"].join(" · ");
  const meetings = library.meetings.filter(
    (m) => m.date >= start && m.date <= end && (!folder || m.folder === folder),
  );
  const stale = result && stamp !== result.stamp;
  function build() {
    if (api.digest)
      api
        .digest(start, end, folder)
        .then((text) => set({ stamp, text }))
        .catch(error);
    else
      set({
        stamp,
        text: meetings
          .map((m) => "## " + m.title + "\n\n" + (m.summary || m.notes))
          .join("\n\n"),
      });
  }
  return (
    <section className="column">
      <section className="settings-card">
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
            disabled={!meetings.length || !start || !end}
            className="primary"
            onClick={build}
          >
            Сформировать
          </button>
        </div>
      </section>
      {result && (
        <section className="settings-card detail">
          {stale && (
            <p role="alert" className="danger">
              Фильтры изменились. Обновите дайджест.
            </p>
          )}
          <div className="line">
            <small className="grow">{result.stamp}</small>
            <button disabled={stale} onClick={() => copy(result.text)}>
              <Copy />
              Копировать
            </button>
          </div>
          <Prose text={result.text} />
        </section>
      )}
    </section>
  );
}
