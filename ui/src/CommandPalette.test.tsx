import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { preview } from "./api/preview";
import { talkTime } from "./components/Transcript";
import type { Meeting } from "./model";

async function launch(change?: (meeting: Meeting) => void) {
  const api = preview();
  const library = await api.load();
  library.preferences.onboarded = true;
  change?.(library.meetings[0]);
  // Wait for the async library load and the shell's shortcut listener.
  await act(async () => {
    render(<App backend={api} />);
  });
  return api;
}

function palette(query = "") {
  fireEvent.keyDown(document, { ctrlKey: true, code: "KeyK", key: "л" });
  const input = screen.getByLabelText("Поиск по встречам");
  if (query) fireEvent.change(input, { target: { value: query } });
  return input;
}
function choose(query: string) {
  fireEvent.keyDown(palette(query), { key: "Enter" });
}
async function chooseAsync(query: string) {
  const input = palette(query);
  await act(async () => {
    fireEvent.keyDown(input, { key: "Enter" });
  });
}
const dialog = () => within(screen.getByRole("dialog"));
const transcript = () =>
  within(screen.getByRole("complementary", { name: "Транскрипт" }));
const seek = () => screen.getByLabelText("Позиция аудио");

describe("Палитра команд", () => {
  it("оставляет Ctrl+K редактору, IME и обработчикам страницы", async () => {
    await launch();
    const keys = { key: "k", ctrlKey: true };
    fireEvent.keyDown(document, { ...keys, isComposing: true });
    const handled = new KeyboardEvent("keydown", {
      ...keys,
      bubbles: true,
      cancelable: true,
    });
    handled.preventDefault();
    fireEvent(document, handled);
    for (const tag of ["textarea", "input", "div"]) {
      const target = document.createElement(tag);
      if (tag === "div") target.setAttribute("contenteditable", "true");
      document.body.append(target);
      fireEvent.keyDown(target, keys);
      target.remove();
    }
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(palette()).toBeVisible();
  });

  it("открывается из меню и по Cmd+K, перемещает выбор и закрывается по Escape", async () => {
    await launch();
    fireEvent.click(screen.getByTitle("Поиск"));
    const input = dialog().getByRole("searchbox");
    expect(input).toHaveFocus();
    const buttons = dialog()
      .getAllByRole("button")
      .filter((b) => b.closest(".command-results"));
    expect(buttons[0]).toHaveAttribute("aria-current", "true");
    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(buttons.at(-1)).toHaveAttribute("aria-current", "true");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(buttons[0]).toHaveAttribute("aria-current", "true");
    fireEvent.mouseEnter(buttons[4]);
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getByText("Задачи", { selector: "h1" })).toBeVisible();
    fireEvent.keyDown(document, { metaKey: true, key: "k" });
    const field = dialog().getByRole("searchbox");
    fireEvent.change(field, { target: { value: "ничего_не_нашлось" } });
    expect(dialog().getByText(/Совпадений нет/)).toBeVisible();
    fireEvent.keyDown(field, { key: "Enter" });
    fireEvent.keyDown(field, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByText("Задачи", { selector: "h1" })).toBeVisible();
  });

  it("находит встречи по конспекту, заметкам, папке и дате, открывает профиль и папку", async () => {
    await launch((m) => {
      m.date = "2025-04-03";
    });
    const input = palette();
    for (const value of [
      "МЕТРИКА",
      "Отправить приглашения",
      "Команда",
      "2025-04-03",
    ]) {
      fireEvent.change(input, { target: { value } });
      expect(
        dialog().getByRole("button", { name: /Планирование спринта/ }),
      ).toBeVisible();
    }
    fireEvent.keyDown(input, { key: "Enter" });
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Планирование спринта",
    );
    choose("лебедева");
    expect(
      screen.getByRole("heading", { level: 2, name: /Анна Лебедева/ }),
    ).toBeVisible();
    choose("Спикер 3");
    const speakerHeading = screen.getByRole("heading", {
      level: 2,
      name: /Спикер 3/,
    });
    expect(speakerHeading).toBeVisible();
    expect(speakerHeading).toHaveTextContent(/Встреч · 1.*Открытых задач/);
    palette("Дизайн");
    fireEvent.click(dialog().getByRole("button", { name: "Дизайн" }));
    expect(screen.getByText("Дизайн", { selector: "h1" })).toBeVisible();
  });

  it("показывает все подходящие реплики и повторно открывает ту же позицию", async () => {
    await launch((m) => {
      m.segments[0].text = "Ищем воронку.";
    });
    const input = palette("воронку");
    const quotes = dialog().getAllByRole("button", { name: /Транскрипт/ });
    expect(quotes).toHaveLength(2);
    expect(quotes[1]).toHaveTextContent("00:44");
    fireEvent.keyDown(input, { key: "ArrowDown" });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(seek()).toHaveValue("44");
    choose("Согласен");
    expect(seek()).toHaveValue("27");
    fireEvent.click(transcript().getByLabelText("Закрыть транскрипт"));
    choose("Согласен");
    expect(seek()).toHaveValue("27");
    expect(document.querySelector(".turn.targeted")).toHaveTextContent(
      "Согласен",
    );
  });

  it("меняет тему, управляет панелью, открывает импорт, дайджест и настройки", async () => {
    await launch();
    choose("Сменить тему");
    expect(document.querySelector(".app")).toHaveAttribute(
      "data-theme",
      "dark",
    );
    choose("Свернуть боковую");
    expect(screen.queryByRole("navigation")).toBeNull();
    choose("Развернуть боковую");
    expect(screen.getByRole("navigation")).toBeVisible();
    choose("Импортировать");
    expect(
      screen.getByRole("dialog", { name: "Импортировать запись" }),
    ).toBeVisible();
    fireEvent.click(dialog().getByLabelText("Закрыть"));
    choose("дайджест");
    expect(screen.getByText("Дайджест", { selector: "h1" })).toBeVisible();
    await chooseAsync("Настройки");
    expect(screen.getByLabelText("Ваше имя")).toBeVisible();
  });

  it("создаёт заметку без записи и исключает повторный запуск активной записи", async () => {
    const api = await launch();
    const create = vi.spyOn(api, "create");
    await chooseAsync("Новая заметка");
    expect(create.mock.calls[0][4]).toBe(false);
    await chooseAsync("Начать запись");
    expect(create.mock.calls[1][4]).toBe(true);
    const input = palette("Начать запись");
    expect(
      dialog().getByRole("button", { name: "Начать запись" }),
    ).toBeDisabled();
    fireEvent.keyDown(input, { key: "Enter" });
    expect(create).toHaveBeenCalledTimes(2);
  });
});

describe("Транскрипт", () => {
  it("сохраняет паузы и наложения, достраивает только отсутствующие границы", () => {
    const stats = talkTime(
      [
        { id: "1", seconds: 0, endSeconds: 1.25, speaker: "А", text: "Раз" },
        { id: "2", seconds: 3, endSeconds: 7, speaker: "Б", text: "Два" },
        { id: "3", seconds: 5, speaker: "А", text: "Три" },
        { id: "4", seconds: 8, endSeconds: 8, speaker: "Б", text: "Четыре" },
      ],
      10,
    );
    expect(stats.blocks.map((b) => [b.start, b.end])).toEqual([
      [0, 1.25],
      [3, 7],
      [5, 8],
      [8, 8],
    ]);
    expect(stats.speakers.map((s) => s.percent)).toEqual([52, 48]);
  });

  it("открывает главу с точностью до миллисекунд и показывает аналитику", async () => {
    await launch((m) => {
      m.bookmarks = [{ id: "ch", at_ms: 27125, label: "Метрика" }];
    });
    await chooseAsync("воронку");
    const chapter = await transcript().findByRole("button", {
      name: /Метрика/,
    });
    fireEvent.click(chapter);
    expect(seek()).toHaveValue("27.125");
    expect(transcript().getByText(/Вопросов · 1/)).toBeVisible();
    expect(
      document.querySelector('.turn[aria-current="time"]'),
    ).toHaveTextContent("Согласен");
  });

  it("строит огибающую из амплитуд WAV и меняет её вместе с каналом", async () => {
    const api = await launch();
    const pcm = new Int16Array(800);
    pcm.fill(12000, 400);
    const blob = () =>
      new Blob([new ArrayBuffer(44), pcm], { type: "audio/wav" });
    vi.spyOn(api, "meetingAudio")
      .mockResolvedValueOnce(blob())
      .mockResolvedValueOnce(undefined);
    vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
    vi.stubGlobal(
      "URL",
      class extends URL {
        static createObjectURL = () => "blob:sample";
        static revokeObjectURL = vi.fn();
      },
    );
    try {
      choose("воронку");
      const wave = document.querySelector<HTMLElement>(".audio-waveform")!;
      await waitFor(() => expect(wave.style.clipPath).toContain("polygon("));
      expect(wave.style.clipPath).toContain("0% 42%");
      expect(wave.style.clipPath).toContain("100% 0%");
      await act(async () => {
        fireEvent.click(transcript().getByText("Собеседники"));
      });
      expect(wave.style.clipPath).toBe("");
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("делит интервалы между спикерами, а совпадающие метки взвешивает по словам", () => {
    const segments = [
      { id: "1", seconds: 0, speaker: "А", text: "Раз" },
      { id: "2", seconds: 0, speaker: "Б", text: "Два три четыре" },
    ];
    for (const duration of [0, 100]) {
      const stats = talkTime(segments, duration);
      expect(stats.speakers.map((s) => s.percent)).toEqual([25, 75]);
      expect(stats.blocks[1].start).toBe(duration / 4);
    }
    expect(talkTime([], 10).speakers).toEqual([]);
  });

  it("показывает интервалы, закладки, доли и сброс подсветки реплик", async () => {
    await launch((m) => {
      m.duration = 100;
      Object.assign(m, {
        bookmarks: [{ id: "tick", at_ms: 17500, label: "Старт" }],
      });
    });
    choose("Планирование спринта");
    fireEvent.click(screen.getByLabelText("Доли речи участников"));
    expect(transcript().getByTitle("Старт")).toHaveStyle({ left: "17.5%" });
    expect(document.querySelectorAll(".audio-block")[1]).toHaveStyle({
      left: "12%",
      width: "15%",
    });
    const speaker = transcript().getByRole("button", {
      name: "Анна Лебедева · 27%",
    });
    fireEvent.click(speaker);
    expect(speaker).toHaveAttribute("aria-pressed", "true");
    expect(document.querySelectorAll(".turn.highlighted")).toHaveLength(2);
    fireEvent.click(transcript().getByRole("button", { name: "Сбросить" }));
    expect(document.querySelector(".turn.highlighted")).toBeNull();
  });

  it("подсвечивает каждое вхождение, переходит по кругу и очищает поиск по Escape", async () => {
    await launch((m) => {
      m.segments[0].text = "План, план. ПЛАН!";
    });
    choose("воронку");
    const field = transcript().getByLabelText("Поиск в транскрипте");
    fireEvent.change(field, { target: { value: "пЛан" } });
    expect(transcript().getByText("1 / 3")).toBeVisible();
    expect(document.querySelectorAll(".turn mark")).toHaveLength(3);
    fireEvent.click(transcript().getByLabelText("Предыдущее совпадение"));
    expect(
      document.querySelector(".turn mark[aria-current]"),
    ).toHaveTextContent("ПЛАН");
    fireEvent.click(transcript().getByLabelText("Следующее совпадение"));
    fireEvent.keyDown(field, { key: "Enter" });
    expect(transcript().getByText("2 / 3")).toBeVisible();
    fireEvent.keyDown(field, { key: "Escape" });
    expect(field).toHaveValue("");
    expect(document.querySelector(".turn mark")).toBeNull();
    fireEvent.change(field, { target: { value: "[нет]" } });
    expect(transcript().getByText("0 / 0")).toBeVisible();
    expect(transcript().getByLabelText("Следующее совпадение")).toBeDisabled();
  });

  it("перематывает на 15 секунд в границах записи, меняет скорость и следует за репликой", async () => {
    await launch((m) => {
      m.duration = 60;
    });
    choose("воронку");
    const panel = transcript();
    const skip = (name: string) =>
      fireEvent.click(panel.getByLabelText(name + " на 15 секунд"));
    skip("Вперёд");
    skip("Вперёд");
    expect(seek()).toHaveValue("60");
    fireEvent.change(seek(), { target: { value: "7.5" } });
    expect(document.querySelector(".audio-cursor")).toHaveStyle({
      left: "12.5%",
    });
    skip("Назад");
    expect(seek()).toHaveValue("0");
    const rate = panel.getByText("1.25×");
    fireEvent.click(rate);
    expect(rate).toHaveAttribute("aria-pressed", "true");
    const scroll = vi.spyOn(
      document.getElementById("turn-s2")!,
      "scrollIntoView",
    );
    scroll.mockClear();
    fireEvent.click(panel.getByLabelText("Воспроизвести"));
    skip("Вперёд");
    expect(scroll).toHaveBeenCalledWith({
      block: "nearest",
      behavior: "smooth",
    });
    expect(document.getElementById("turn-s2")).toHaveAttribute(
      "aria-current",
      "time",
    );
    fireEvent.click(panel.getByRole("button", { name: "Следить" }));
    scroll.mockClear();
    skip("Назад");
    skip("Вперёд");
    expect(scroll).not.toHaveBeenCalled();
  });
});
