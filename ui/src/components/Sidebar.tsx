import { useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  AudioLines,
  MessageCircle,
  NotebookText,
  ListChecks,
  Users,
  Layers,
  Newspaper,
  ChevronRight,
  Folder,
  Settings,
  Moon,
  Sun,
  Plus,
  Search,
  PanelLeft,
} from "lucide-react";
import { useWorkspace } from "../context";
import { FolderForm } from "./Library";
import type { Page } from "../model";
const icons = {
  Встречи: NotebookText,
  Чат: MessageCircle,
  Задачи: ListChecks,
  Люди: Users,
  Серии: Layers,
  Дайджест: Newspaper,
  Настройки: Settings,
};

export function Sidebar({ collapse }: { collapse: () => void }) {
  const {
    tasks,
    folder,
    page,
    go,
    library,
    settings,
    addFolder,
    canBack,
    canForward,
    back,
    forward,
  } = useWorkspace();
  const [visible, show] = useState(true),
    [adding, add] = useState(false);
  function nav(p: Exclude<Page, "Поиск" | "Встреча">) {
    const Icon = icons[p];
    return (
      <button
        key={p}
        aria-current={
          page === p && (!folder || p !== "Встречи") ? "page" : undefined
        }
        onClick={() => go(p)}
      >
        <Icon />
        {p}{" "}
        {p === "Задачи" && (
          <span className="badge">{tasks.filter((t) => !t.done).length}</span>
        )}
      </button>
    );
  }
  return (
    <nav aria-label="Навигация">
      <div className="line brand">
        <AudioLines className="green" />
        <strong className="grow">Notetaker</strong>
        <button
          aria-label="Назад по истории"
          title={
            navigator.platform.includes("Mac")
              ? "Назад (⌘[)"
              : "Назад (Alt+←)"
          }
          disabled={!canBack}
          onClick={back}
        >
          <ArrowLeft />
        </button>
        <button
          aria-label="Вперёд по истории"
          title={
            navigator.platform.includes("Mac")
              ? "Вперёд (⌘])"
              : "Вперёд (Alt+→)"
          }
          disabled={!canForward}
          onClick={forward}
        >
          <ArrowRight />
        </button>
        <button aria-label="Скрыть меню" onClick={collapse}>
          <PanelLeft />
        </button>
      </div>
      <button className="outline" onClick={() => go("Поиск", folder)}>
        <Search />
        Поиск<kbd>{navigator.platform.includes("Mac") ? "⌘K" : "Ctrl K"}</kbd>
      </button>
      {nav("Встречи")}
      {nav("Чат")}
      {nav("Задачи")}
      <button
        className="section"
        aria-expanded={visible}
        onClick={() => show(!visible)}
      >
        <ChevronRight />
        Обзор
      </button>
      {visible && (
        <>
          {nav("Люди")}
          {nav("Серии")}
          {nav("Дайджест")}
        </>
      )}
      <div className="line section">
        <span className="grow">Папки</span>
        <button aria-label="Новая папка" onClick={() => add(true)}>
          <Plus />
        </button>
      </div>
      {library.folders.map((f) => (
        <button
          key={f}
          aria-current={folder === f && page === "Встречи" ? "page" : undefined}
          onClick={() => go("Встречи", f)}
        >
          <Folder />
          <span className="ellipsis grow">{f}</span>{" "}
          <small>{library.meetings.filter((m) => m.folder === f).length}</small>
        </button>
      ))}
      <div className="bottom line">
        {nav("Настройки")}
        <button
          aria-label="Сменить тему"
          onClick={() => settings({ dark: !library.preferences.dark })}
        >
          {library.preferences.dark ? <Sun /> : <Moon />}
        </button>
      </div>
      {adding && <FolderForm close={() => add(false)} submit={addFolder} />}
    </nav>
  );
}
