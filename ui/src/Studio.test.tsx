import {
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { preview } from "./api/preview";
import { studio } from "./api/studio";
import { Indicator } from "./components/Indicator";
import { TemplateStudio } from "./components/TemplateStudio";

const button = (name: string | RegExp) => screen.getByRole("button", { name });
const click = (name: string | RegExp) => fireEvent.click(button(name));
const change = (name: string, value: string) =>
  fireEvent.change(screen.getByLabelText(name), { target: { value } });

async function start() {
  render(<App backend={preview()} />);
  fireEvent.click(await screen.findByText("Начать"));
  await screen.findByText("Встречи", { selector: "h1" });
}

afterEach(() => vi.unstubAllGlobals());

describe("Студия шаблонов", () => {
  it("обновляет список шаблонов после каждого изменения без перезапуска", async () => {
    const api = preview();
    const reload = vi.spyOn(api, "templates");
    render(<App backend={api} />);
    fireEvent.click(await screen.findByText("Начать"));
    click("Настройки");
    click("Шаблоны");
    await screen.findByText("Встроенный");
    click("Дублировать");
    await screen.findByText("Копия создана");
    change("Название шаблона", "Мой обзор");
    click("Сохранить шаблон");
    await screen.findByText("Шаблон сохранён");
    expect(reload).toHaveBeenCalledTimes(3);
    click("Встречи");
    fireEvent.click(await screen.findByText(/Толк · Команда/));
    expect(
      within(screen.getByLabelText("Шаблон")).getByText("Мой обзор"),
    ).toBeInTheDocument();
    click("Настройки");
    click("Шаблоны");
    await screen.findByText("Встроенный");
    change("Выбор шаблона", "general-copy");
    click("Удалить шаблон");
    click("Удалить");
    await screen.findByText("Шаблон удалён");
    expect(reload).toHaveBeenCalledTimes(4);
  });

  it("защищает встроенный шаблон и позволяет редактировать и удалять копию", async () => {
    render(<TemplateStudio />);
    await screen.findByText("Встроенный");
    expect(screen.queryByLabelText("Удалить шаблон")).toBeNull();
    click("Дублировать");
    await screen.findByText("Копия создана");
    expect(screen.getByLabelText("Название шаблона")).toHaveValue(
      "Общий · копия",
    );
    change("Инструкция для AI", "## Важные решения");
    expect(
      within(screen.getByLabelText("Предпросмотр шаблона")).getByRole(
        "heading",
        { name: "Важные решения" },
      ),
    ).toBeVisible();
    click("Сохранить шаблон");
    await screen.findByText("Шаблон сохранён");
    click("Удалить шаблон");
    click("Оставить");
    expect(screen.getByLabelText("Инструкция для AI")).toHaveValue(
      "## Важные решения",
    );
    click("Удалить шаблон");
    click("Удалить");
    await screen.findByText("Шаблон удалён");
    expect(screen.queryByText("Общий · копия")).toBeNull();
    expect(screen.getByText("Встроенный")).toBeVisible();
  });
  it("проверяет идентификатор, занятые имена и пустые поля перед созданием", async () => {
    render(<TemplateStudio />);
    await screen.findByText("Встроенный");
    click("Новый шаблон");
    change("Название шаблона", "Обзор недели");
    change("Описание", "Для команды");
    change("Идентификатор", "../notes");
    expect(button("Сохранить шаблон")).toBeDisabled();
    change("Идентификатор", "general");
    expect(screen.getByText("Такой идентификатор уже занят.")).toBeVisible();
    change("Идентификатор", "week-1");
    change("Инструкция для AI", "   ");
    expect(button("Сохранить шаблон")).toBeDisabled();
    change("Инструкция для AI", "Выдели три главных итога.");
    click("Сохранить шаблон");
    await screen.findByText("Шаблон сохранён");
    expect(screen.getByLabelText("Выбор шаблона")).toHaveValue("week-1");
  });
  it("показывает ошибку нативной команды без подмены демоданными", async () => {
    const invoke = vi.fn().mockRejectedValue("Нет доступа к библиотеке");
    vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
    render(<TemplateStudio />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Нет доступа");
    expect(invoke.mock.calls[0][0]).toBe("list_templates_detailed");
    expect(screen.queryByText("Встроенный")).toBeNull();
  });
});

describe("Разделы настроек и обзор", () => {
  it("передаёт только поля конфигурации в нативные команды", async () => {
    await start();
    click("Настройки");
    const config = {
      enabled: false,
      watch_dir: "/meetings",
      folder: null,
      mode: "local",
      interval_secs: 30,
      auto_summary: true,
    };
    const snippets = [{ trigger: "команда", text: "Проект" }];
    const invoke = vi.fn(async (command: string, args?: unknown) => {
      if (command === "dictation_status")
        return {
          phase: "idle",
          enabled: true,
          hotkey: "Alt+D",
          snippets,
          auto_paste: false,
          show_indicator: false,
        };
      if (command === "dictation_history") return [];
      if (command === "watch_inbox_status" || command === "save_watch_inbox")
        return {
          ...config,
          running: false,
          processed_count: 42,
          quarantined_count: 0,
        };
      if (command !== "save_dictation_config") throw Error(String(args));
    });
    vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
    click("Диктовка и импорт");
    fireEvent.click(
      await screen.findByLabelText("Показывать индикатор диктовки"),
    );
    click("Сохранить диктовку");
    await screen.findByText("Диктовка сохранена");
    expect(
      invoke.mock.calls.find(([name]) => name === "save_dictation_config")?.[1],
    ).toEqual({
      enabled: true,
      hotkey: "Alt+D",
      snippets,
      autoPaste: false,
      showIndicator: true,
    });
    fireEvent.click(screen.getByLabelText("Импортировать автоматически"));
    click("Сохранить импорт");
    await screen.findByText("Настройки импорта сохранены");
    expect(
      invoke.mock.calls.find(([name]) => name === "save_watch_inbox")?.[1],
    ).toEqual({
      config: { ...config, enabled: true },
    });
  });
  it("фильтрует разделы по содержимому и открывает шаблоны", async () => {
    await start();
    click("Настройки");
    change("Поиск настроек", "Инструкция");
    expect(screen.queryByRole("button", { name: "Основные" })).toBeNull();
    click("Шаблоны");
    expect(await screen.findByText("Встроенный")).toBeVisible();
    expect(screen.getByLabelText("Поиск настроек")).toHaveValue("");
    click("Основные");
    expect(screen.getByLabelText("Ваше имя")).toBeVisible();
  });
  it("сохраняет подстановки, отменяет последнюю диктовку и обновляет счётчики", async () => {
    await start();
    click("Настройки");
    click("Диктовка и импорт");
    await screen.findByLabelText("Фраза 1");
    click("Добавить подстановку");
    expect(button("Сохранить диктовку")).toBeDisabled();
    change("Фраза 2", "мой город");
    change("Подстановка 2", "Москва");
    click("Сохранить диктовку");
    await screen.findByText("Диктовка сохранена");
    expect((await studio.dictation()).snippets[1].text).toBe("Москва");
    click("Отменить последнюю");
    await waitFor(() =>
      expect(screen.queryByText(/Давайте обсудим/)).toBeNull(),
    );
    fireEvent.click(screen.getByLabelText("Импортировать автоматически"));
    expect(button("Сохранить импорт")).toBeDisabled();
    click("Выбрать папку");
    await screen.findByDisplayValue("~/Записи встреч");
    click("Сохранить импорт");
    await screen.findByText("Настройки импорта сохранены");
    click("Проверить сейчас");
    expect(await screen.findByText("Обработано · 13")).toBeVisible();
  });
  it("фильтрует задачи по статусу и ответственному, сохраняя общий прогресс", async () => {
    await start();
    click(/^Задачи 3/);
    fireEvent.click(screen.getByLabelText("Подготовить макеты"));
    const progress = screen.getByRole("progressbar");
    expect(progress).toHaveValue(1);
    expect(progress).toHaveAttribute("max", "3");
    click("Открытые");
    expect(screen.queryByLabelText("Подготовить макеты")).toBeNull();
    click("Выполненные");
    expect(screen.getByLabelText("Подготовить макеты")).toBeChecked();
    click("Все");
    change("Поиск по задаче или ответственному", "аНнА");
    expect(screen.getByText("Выполнено 1 из 1")).toBeVisible();
    expect(screen.queryByLabelText("Проверить аналитику")).toBeNull();
  });
  it("показывает инициалы и число задач участника", async () => {
    await start();
    click("Люди");
    const row = button(/Анна Лебедева/);
    expect(row).toHaveTextContent("АЛ");
    expect(row).toHaveTextContent("Открытых задач · 1");
    fireEvent.click(row);
    expect(button("← Все участники")).toBeVisible();
  });
});

describe("Индикатор", () => {
  it("отображает паузу, время и выключенный микрофон", async () => {
    const invoke = vi.fn().mockResolvedValue({
      phase: "paused",
      elapsed_ms: 65000,
      mic_muted: true,
      mic_level: 0,
      system_level: 0.3,
      channel_warnings: [],
    });
    vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
    render(<Indicator />);
    expect(await screen.findByText("01:05")).toBeVisible();
    expect(button("Продолжить")).toHaveAttribute("aria-pressed", "true");
    expect(button("Включить микрофон")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByLabelText("Система")).toHaveValue(0.3);
  });
  it("показывает активную диктовку без команд управления встречей", async () => {
    vi.stubGlobal("__TAURI_INTERNALS__", {
      invoke: async (command: string) =>
        command === "recording_status"
          ? { phase: "idle" }
          : { phase: "listening" },
    });
    render(<Indicator />);
    expect(await screen.findByText("Диктовка")).toBeVisible();
    expect(screen.queryByLabelText("Стоп")).toBeNull();
  });
  it("сохраняет состояние покоя в деморежиме", async () => {
    render(<Indicator />);
    expect(await screen.findByText("Нет записи")).toBeVisible();
    expect(button("Скрыть")).toBeVisible();
  });
});
