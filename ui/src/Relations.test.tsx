import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { preview } from "./api/preview";
import { relatedMeetings, topicTimeline } from "./api/relations";
import type { Meeting } from "./model";

async function launch(prepare?: (meetings: Meeting[]) => void) {
  const api = preview();
  const library = await api.load();
  library.preferences.onboarded = true;
  prepare?.(library.meetings);
  await act(async () => {
    render(<App backend={api} />);
  });
}

const click = (name: string | RegExp) =>
  fireEvent.click(screen.getByRole("button", { name }));
const search = (value: string) =>
  fireEvent.change(
    screen.getByPlaceholderText("Введите тему, решение или клиента…"),
    { target: { value } },
  );
const mentions = () => screen.findByRole("list", { name: "Упоминания темы" });

afterEach(() => vi.unstubAllGlobals());

describe("Похожие встречи", () => {
  it("показывает четыре связи с причинами и открывает выбранную встречу", async () => {
    await launch();
    click(/^Планирование спринта/);
    const strip = within(
      await screen.findByRole("region", { name: "Похожие встречи" }),
    );
    const rows = strip.getAllByRole("button");
    expect(rows).toHaveLength(4);
    expect(rows[0]).toHaveTextContent("Планирование запуска");
    expect(rows[0]).toHaveTextContent("Та же серия");
    expect(rows[0]).toHaveTextContent("Общие участники: Павел Орлов, Иван");
    expect(rows[0]).toHaveTextContent("Команда");
    expect(rows[0].querySelector("time")).toBeVisible();
    expect(strip.queryByText("Планирование спринта")).toBeNull();
    fireEvent.click(rows[0]);
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Планирование запуска",
    );
    click("Назад");
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Планирование спринта",
    );
  });

  it("скрывает всю секцию без связей", async () => {
    await launch((meetings) => meetings.splice(1));
    vi.useFakeTimers();
    click(/^Планирование спринта/);
    await act(async () => vi.advanceTimersByTimeAsync(500));
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Планирование спринта",
    );
    expect(screen.queryByText("Похожие встречи")).toBeNull();
  });

  it("не открывает другую копию похожей встречи с тем же идентификатором", async () => {
    await launch((meetings) => {
      const copy = meetings[1];
      copy.id = meetings[5].id;
      copy.people = [];
    });
    click(/^Планирование спринта/);
    const strip = within(
      await screen.findByRole("region", { name: "Похожие встречи" }),
    );
    fireEvent.click(
      strip.getByRole("button", { name: /Планирование запуска/ }),
    );
    expect(
      screen.getByText(/несколько встреч с одинаковым идентификатором/),
    ).toBeVisible();
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Планирование спринта",
    );
  });
});

describe("Хронология темы", () => {
  it("предупреждает о совпадающих идентификаторах в разных папках", async () => {
    await launch((meetings) => {
      meetings[2].id = meetings[0].id;
    });
    click("Дайджест");
    click("Хронология темы");
    fireEvent.change(screen.getByLabelText("Папка хронологии"), {
      target: { value: "Дизайн" },
    });
    search("Решили");
    fireEvent.click(
      within(await mentions()).getByRole("button", {
        name: "Ревью мобильного приложения",
      }),
    );
    expect(
      screen.getByText(/несколько встреч с одинаковым идентификатором/),
    ).toBeVisible();
    expect(screen.queryByLabelText("Название встречи")).toBeNull();
  });

  it("не открывает источник из другой папки по устаревшему результату", async () => {
    await launch();
    click("Дайджест");
    click("Хронология темы");
    fireEvent.change(screen.getByLabelText("Папка хронологии"), {
      target: { value: "Дизайн" },
    });
    const invoke = vi.fn().mockResolvedValue([
      {
        meeting_id: "demo",
        title: "Старая копия",
        folder: "Команда",
        started_at: "2026-01-01T00:00:00Z",
        excerpt: "Задача",
        match_count: 1,
      },
    ]);
    vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
    search("Задача");
    fireEvent.click(within(await mentions()).getByRole("button"));
    expect(
      screen.getByText(/Встреча не найдена в указанной папке/),
    ).toBeVisible();
    expect(screen.queryByLabelText("Название встречи")).toBeNull();
  });

  it("подсвечивает исходные слова после İ без смещения границ", async () => {
    await launch(([meeting]) => {
      meeting.summary = "İstanbul · МЕТКА и İ метка.";
    });
    click("Дайджест");
    click("Хронология темы");
    search("метка");
    const list = within(await mentions());
    expect(list.getAllByRole("mark").map((mark) => mark.textContent)).toEqual([
      "МЕТКА",
      "метка",
    ]);
    expect(list.getByRole("paragraph")).toHaveTextContent(
      "İstanbul · МЕТКА и İ метка.",
    );
  });

  it("сохраняет целые эмодзи на обеих границах фрагмента", async () => {
    const [meeting] = (await preview().load()).meetings;
    const excerpt = "😀" + "а".repeat(63) + "Метка" + "б".repeat(122) + "🦊";
    meeting.summary = "До" + excerpt + "после";
    const [row] = await topicTimeline([meeting], "метка", null);
    expect(row.excerpt).toBe("…" + excerpt + "…");
  });

  it("ищет без учёта регистра, сортирует, фильтрует по папке и открывает источник", async () => {
    await launch();
    click("Дайджест");
    click("Хронология темы");
    expect(screen.queryByRole("button", { name: "Сформировать" })).toBeNull();
    search("  реШиЛИ ");
    const list = within(await mentions());
    expect(list.getAllByRole("button").map((b) => b.textContent)).toEqual([
      "Планирование запуска",
      "Ретроспектива",
      "Ревью мобильного приложения",
      "Планирование спринта",
    ]);
    expect(list.getAllByText("Решили", { selector: "mark" })).toHaveLength(4);
    fireEvent.change(screen.getByLabelText("Папка хронологии"), {
      target: { value: "Дизайн" },
    });
    const filtered = within(await mentions());
    expect(filtered.getAllByRole("button")).toHaveLength(1);
    expect(filtered.getByText("1 совпадение")).toBeVisible();
    expect(filtered.getByRole("paragraph")).toHaveTextContent(
      "Прототип Решили упростить первый экран.",
    );
    fireEvent.click(
      filtered.getByRole("button", { name: "Ревью мобильного приложения" }),
    );
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Ревью мобильного приложения",
    );
  });

  it("не заменяет выдачу поздним ответом на предыдущий запрос", async () => {
    await launch();
    click("Дайджест");
    click("Хронология темы");
    vi.useFakeTimers();
    let finish!: (rows: unknown[]) => void;
    const first = new Promise<unknown[]>((resolve) => {
      finish = resolve;
    });
    const invoke = vi.fn().mockReturnValueOnce(first).mockResolvedValueOnce([]);
    vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
    search("ранний");
    await act(async () => vi.advanceTimersByTimeAsync(300));
    search("последний");
    await act(async () => vi.advanceTimersByTimeAsync(300));
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(screen.getByText("Совпадений не найдено.")).toBeVisible();
    await act(async () => {
      finish([
        {
          meeting_id: "demo",
          title: "Старый ответ",
          started_at: "2026-01-01T00:00:00Z",
          excerpt: "ранний",
          match_count: 1,
        },
      ]);
    });
    expect(screen.queryByText("Старый ответ")).toBeNull();
    expect(screen.getByText("Совпадений не найдено.")).toBeVisible();
  });

  it("считает буквальные совпадения в конспекте, заметках, репликах и названии", async () => {
    await launch(([meeting]) => {
      meeting.title = "A+B";
      meeting.summary = "Бюджет A+B или a+b";
      meeting.notes = "A+B";
      meeting.segments[0].text = "Назначить A+B";
    });
    click("Дайджест");
    click("Сформировать");
    click("Хронология темы");
    search("A+B");
    const list = within(await mentions());
    expect(list.getByText("5 совпадений")).toBeVisible();
    expect(list.getAllByText(/a\+b/i, { selector: "mark" })).toHaveLength(2);
    search("несуществующая тема");
    expect(await screen.findByText("Совпадений не найдено.")).toBeVisible();
    search("");
    expect(screen.queryByText("Совпадений не найдено.")).toBeNull();
    fireEvent.click(
      within(screen.getByRole("group", { name: "Обзор встреч" })).getByRole(
        "button",
        { name: "Дайджест" },
      ),
    );
    expect(screen.getByText("Итоги встреч")).toBeVisible();
  });
});

it("передаёт параметры в Tauri и не подменяет ошибку демоданными", async () => {
  const invoke = vi
    .fn()
    .mockResolvedValueOnce([])
    .mockRejectedValueOnce(new Error("Нет доступа"));
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  await relatedMeetings([], "id");
  expect(invoke.mock.calls[0].slice(0, 2)).toEqual([
    "related_meetings",
    { id: "id", limit: 4 },
  ]);
  await expect(topicTimeline([], " план ", "Команда")).rejects.toThrow(
    "Нет доступа",
  );
  expect(invoke.mock.calls[1].slice(0, 2)).toEqual([
    "topic_timeline",
    { query: "план", folder: "Команда", limit: 20 },
  ]);
});
