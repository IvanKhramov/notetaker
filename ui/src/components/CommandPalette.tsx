import { useLayoutEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDown,
  ArrowUp,
  AudioLines,
  CornerDownLeft,
  FileUp,
  Folder,
  ListChecks,
  MessageSquareQuote,
  Moon,
  Newspaper,
  NotebookText,
  PanelLeft,
  Search,
  Settings,
  SquarePen,
  Sun,
  UserRound,
  type LucideIcon,
} from "lucide-react";
import { useWorkspace } from "../context";
import { clock, prettyDate, type Meeting } from "../model";

type Result = {
  title: string;
  icon: LucideIcon;
  detail?: string;
  snippet?: string;
  disabled?: boolean;
  keepOpen?: boolean;
  run: () => void;
};

function snippet(text: string, query: string) {
  const index = text.toLowerCase().indexOf(query);
  if (!query || index < 0) return text.slice(0, 120);
  return (
    <>
      {index > 26 && "…"}
      {text.slice(Math.max(0, index - 26), index)}
      <mark>{text.slice(index, index + query.length)}</mark>
      {text.slice(index + query.length, index + query.length + 78)}
    </>
  );
}

function indexMeeting(m: Meeting) {
  const date = prettyDate(m.date);
  const detail = [m.folder, date, m.time].filter(Boolean).join(" · ");
  return {
    m,
    detail,
    keywords: [m.title, detail, m.date, m.summary, m.notes]
      .join("\n")
      .toLowerCase(),
    turns: m.segments.map((segment) => ({
      segment,
      text: segment.text.toLowerCase(),
    })),
  };
}

export function CommandPalette({
  close,
  toggleSidebar,
  hidden,
  busy,
}: {
  close: () => void;
  toggleSidebar: () => void;
  hidden: boolean;
  busy: boolean;
}) {
  const {
    library,
    folder,
    recording,
    create,
    go,
    open,
    person,
    settings,
    importRecording,
  } = useWorkspace();
  const [query, setQuery] = useState("");
  const [all, setAll] = useState(!folder);
  const [selected, select] = useState(0);
  const [expanded, expand] = useState<string[]>([]);
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const active = useRef<HTMLButtonElement>(null);
  const needle = query.trim().toLowerCase();
  const dark = library.preferences.dark;
  const index = useMemo(
    () => library.meetings.map(indexMeeting),
    [library.meetings],
  );
  const actions: Result[] = [
    {
      title: "Начать запись",
      icon: AudioLines,
      run: () => create(),
      disabled: busy || !!recording,
    },
    {
      title: "Новая заметка",
      icon: SquarePen,
      run: () => create(undefined, "", false),
      disabled: busy,
    },
    {
      title: "Импортировать файл или ссылку",
      icon: FileUp,
      run: importRecording,
    },
    { title: "Открыть дайджест", icon: Newspaper, run: () => go("Дайджест") },
    { title: "Открыть задачи", icon: ListChecks, run: () => go("Задачи") },
    {
      title: "Сменить тему",
      icon: dark ? Sun : Moon,
      run: () => settings({ dark: !dark }),
    },
    { title: "Настройки", icon: Settings, run: () => go("Настройки") },
    {
      title: (hidden ? "Развернуть" : "Свернуть") + " боковую панель",
      icon: PanelLeft,
      run: toggleSidebar,
    },
  ];
  const matches = (s: string) => s.toLowerCase().includes(needle);
  const libraryGroups = useMemo<[string, Result[]][]>(() => {
    const meetings: Result[] = [],
      quotes: Result[] = [];
    const names = new Set<string>();
    for (const { m, detail, keywords, turns } of index) {
      if (!all && folder !== m.folder) continue;
      if (keywords.includes(needle)) {
        meetings.push({
          title: m.title,
          detail,
          icon: NotebookText,
          run: () => open(m.id),
          snippet: needle && matches(m.notes) ? m.notes : m.summary || m.notes,
        });
      }
      for (const name of m.people) names.add(name);
      for (const { segment, text } of turns) {
        names.add(segment.speaker);
        if (needle && text.includes(needle)) {
          quotes.push({
            title: m.title,
            detail: "Транскрипт · " + clock(segment.seconds),
            icon: MessageSquareQuote,
            snippet: segment.text,
            run: () => open(m.id, segment.id),
          });
        }
      }
    }
    return [
      ["Встречи", meetings],
      ["Транскрипты", quotes],
      [
        "Люди",
        [...names]
          .filter((name) => name && matches(name))
          .map((title) => ({
            title,
            icon: UserRound,
            run: () => person(title),
          })),
      ],
      [
        "Папки",
        library.folders.filter(matches).map((title) => ({
          title,
          icon: Folder,
          run: () => go("Встречи", title),
        })),
      ],
    ];
  }, [index, folder, all, needle, open, go, person, library.folders]);
  const groups: [string, Result[]][] = [
    ["Быстрые действия", actions.filter((action) => matches(action.title))],
    ...libraryGroups,
  ];
  const rows = groups.flatMap(([group, items]) => {
    const shown = expanded.includes(group) ? items : items.slice(0, 10);
    if (shown.length < items.length) {
      shown.push({
        title: "Показать все · " + items.length,
        icon: ArrowDown,
        keepOpen: true,
        run: () => expand([...expanded, group]),
      });
    }
    return shown.map((item, i) => ({ group, item, first: !i }));
  });
  const cursor =
    rows[selected] && !rows[selected].item.disabled
      ? selected
      : rows.findIndex(({ item }) => !item.disabled);

  useLayoutEffect(() => {
    const modal = dialog.current!;
    modal.showModal();
    input.current?.focus();
    return () => modal.close();
  }, []);
  useLayoutEffect(() => {
    active.current?.scrollIntoView({ block: "nearest" });
  }, [cursor, query, all]);

  function reset() {
    select(0);
    expand([]);
    input.current?.focus();
  }
  function move(direction: number) {
    if (cursor < 0) return;
    let next = cursor;
    do {
      next = (next + direction + rows.length) % rows.length;
    } while (rows[next].item.disabled);
    select(next);
    input.current?.focus();
  }

  return (
    <dialog
      ref={dialog}
      className="command-palette"
      aria-label="Палитра команд"
      onCancel={(e) => {
        e.preventDefault();
        close();
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) close();
      }}
      onKeyDown={(e) => {
        if (e.nativeEvent.isComposing) return;
        if (e.key === "Escape") {
          e.preventDefault();
          e.stopPropagation();
          close();
        } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
          e.preventDefault();
          move(e.key === "ArrowDown" ? 1 : -1);
        } else if (e.key === "Enter" && e.target === input.current) {
          e.preventDefault();
          active.current?.click();
        }
      }}
    >
      <div className="command-field line">
        <Search />
        <input
          type="search"
          className="grow"
          ref={input}
          aria-label="Поиск по встречам"
          placeholder="Команда, встреча, фраза или имя…"
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            reset();
          }}
        />
        <button onClick={close} aria-label="Закрыть палитру">
          <kbd>Esc</kbd>
        </button>
      </div>
      {folder && (
        <div className="command-scope line">
          <button
            aria-pressed={!all}
            onClick={() => {
              setAll(false);
              reset();
            }}
          >
            Папка · {folder}
          </button>
          <button
            aria-pressed={all}
            onClick={() => {
              setAll(true);
              reset();
            }}
          >
            {all ? "Вся библиотека" : "Искать во всей библиотеке"}
          </button>
        </div>
      )}
      <div className="command-results">
        {!rows.length && (
          <p className="muted" role="status">
            Совпадений нет. Попробуйте другую фразу.
          </p>
        )}
        {rows.map(({ group, item, first }, i) => (
          <div key={group + i}>
            {first && <h3>{group}</h3>}
            <button
              ref={i === cursor ? active : null}
              aria-current={i === cursor ? "true" : undefined}
              disabled={item.disabled}
              onMouseEnter={() => {
                if (!item.disabled) select(i);
              }}
              onFocus={() => select(i)}
              onClick={() => {
                if (!item.keepOpen) close();
                item.run();
              }}
            >
              <item.icon />
              <span className="grow">
                <span className="line">
                  <strong className="grow ellipsis">{item.title}</strong>
                  <small className="ellipsis">{item.detail}</small>
                </span>
                {item.snippet && (
                  <small className="ellipsis">
                    {snippet(item.snippet, needle)}
                  </small>
                )}
              </span>
              <CornerDownLeft className="command-return" />
            </button>
          </div>
        ))}
      </div>
      <div className="command-hints line">
        <span className="grow ellipsis" role="status">
          {cursor >= 0 && (
            <>
              Выбрано · {rows[cursor].item.title} {rows[cursor].item.detail}
            </>
          )}
        </span>
        <ArrowUp />
        <ArrowDown /> Выбрать <CornerDownLeft /> Выполнить
      </div>
    </dialog>
  );
}
