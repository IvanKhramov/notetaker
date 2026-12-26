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

async function launch() {
  const api = preview();
  const data = await api.load();
  data.preferences.onboarded = true;
  await act(async () => {
    render(<App backend={api} />);
  });
  return api;
}

const button = (name: string | RegExp) => screen.getByRole("button", { name });
const click = (name: string | RegExp) => fireEvent.click(button(name));
const key = (key: string, options: KeyboardEventInit = {}) =>
  fireEvent.keyDown(document, { key, ...options });
const select = (name: string) =>
  fireEvent.click(screen.getByLabelText("Выбрать " + name));
const batch = () =>
  screen.queryByRole("group", { name: "Действия с выбранными встречами" });
const sprint = "Планирование спринта";
const retro = "Ретроспектива";

function delaySave(api: Awaited<ReturnType<typeof launch>>) {
  let reject!: (error: Error) => void;
  const pending = new Promise<void>((_, fail) => {
    reject = fail;
  });
  const save = vi.spyOn(api, "save").mockReturnValueOnce(pending);
  return { save, reject };
}

describe("Сочетания клавиш", () => {
  it("открывает справку по ?, показывает настроенные клавиши и закрывается по Esc", async () => {
    const api = await launch();
    await api.saveHotkeys({
      hotkey: "Alt+Shift+R",
      recap_hotkey: "",
      bookmark_hotkey: "Alt+M",
    });
    key("?", { shiftKey: true });
    const dialog = within(
      screen.getByRole("dialog", { name: "Сочетания клавиш" }),
    );
    for (const name of [
      "Навигация",
      "Запись и диктовка",
      "Встреча и редактор",
    ]) {
      expect(dialog.getByRole("heading", { name })).toBeVisible();
    }
    expect(await dialog.findByText("R", { selector: "kbd" })).toBeVisible();
    expect(dialog.getByText("?", { selector: "kbd" })).toBeVisible();
    key("Escape");
    expect(screen.queryByRole("dialog")).toBeNull();
    await act(async () => {
      click("Сочетания клавиш");
    });
    click("Закрыть");
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("не перехватывает ввод, композицию, обработанные события и клавиши в других окнах", async () => {
    await launch();
    const { getByTestId } = render(
      <>
        <textarea data-testid="text" />
        <div contentEditable="plaintext-only">
          <span data-testid="nested" />
        </div>
        <div contentEditable data-testid="rich" />
        <button data-testid="handled" onKeyDown={(e) => e.preventDefault()} />
      </>,
    );
    for (const target of [
      screen.getByLabelText("Спросить"),
      getByTestId("text"),
      getByTestId("nested"),
      getByTestId("rich"),
    ]) {
      expect(fireEvent.keyDown(target, { key: "?" })).toBe(true);
    }
    fireEvent.keyDown(getByTestId("handled"), { key: "?" });
    key("?", { isComposing: true });
    key("?", { ctrlKey: true });
    expect(screen.queryByRole("dialog")).toBeNull();
    key("k", { ctrlKey: true });
    key("?");
    expect(screen.getByRole("dialog")).toHaveAccessibleName("Палитра команд");
  });
});

describe("Режим фокуса", () => {
  it("оставляет Ctrl/Cmd+Shift+F редактору и полям ввода", async () => {
    await launch();
    click(/^Планирование спринта/);
    const editor = render(
      <>
        <textarea data-testid="plain" />
        <div contentEditable>
          <span data-testid="nested" />
        </div>
      </>,
    );
    for (const target of [
      screen.getByLabelText("Название встречи"),
      editor.getByTestId("plain"),
      editor.getByTestId("nested"),
    ]) {
      for (const modifier of [{ ctrlKey: true }, { metaKey: true }]) {
        expect(
          fireEvent.keyDown(target, { key: "F", shiftKey: true, ...modifier }),
        ).toBe(true);
        expect(button("Режим фокуса")).toBeVisible();
      }
    }
  });

  it("срабатывает только во встрече, не конфликтует с поиском и сохраняет черновик", async () => {
    await launch();
    const focus = () =>
      key("А", { code: "KeyF", ctrlKey: true, shiftKey: true });
    focus();
    expect(
      screen.queryByRole("button", { name: /Выйти из фокуса/ }),
    ).toBeNull();
    click(/^Планирование спринта/);
    const draft = screen.getByLabelText("Спросить");
    fireEvent.change(draft, { target: { value: "Черновик" } });
    focus();
    expect(draft).not.toBeVisible();
    expect(screen.queryByRole("navigation")).toBeNull();
    expect(screen.queryByLabelText("Найти в документе")).toBeNull();
    key("f", { ctrlKey: true });
    expect(screen.getByLabelText("Найти в документе")).toBeVisible();
    key("Escape");
    expect(screen.queryByLabelText("Найти в документе")).toBeNull();
    expect(button(/Выйти из фокуса/)).toBeVisible();
    key("Escape");
    expect(screen.getByRole("navigation")).toBeVisible();
    expect(draft).toBeVisible();
    expect(draft).toHaveValue("Черновик");
  });

  it("возвращает исходную видимость меню и сбрасывается при переходе", async () => {
    await launch();
    click(/^Планирование спринта/);
    click("Скрыть меню");
    click("Режим фокуса");
    click(/Выйти из фокуса/);
    expect(button("Показать меню")).toBeVisible();
    const focus = () => key("F", { metaKey: true, shiftKey: true });
    focus();
    expect(button(/Выйти из фокуса/)).toBeVisible();
    focus();
    expect(button("Режим фокуса")).toBeVisible();
    click("Режим фокуса");
    click("Назад");
    expect(screen.getByLabelText("Спросить")).toBeVisible();
    click(/^Ретроспектива/);
    expect(button("Режим фокуса")).toBeVisible();
    focus();
    key("j", { ctrlKey: true });
    expect(screen.getByLabelText("Спросить")).toHaveFocus();
  });
});

describe("Действия с выбранными встречами", () => {
  it("показывает панель только при выборе, меняет выбор по клику на строку и снимает по Esc", async () => {
    await launch();
    expect(batch()).toBeNull();
    select(sprint);
    click(/^Ретроспектива/);
    expect(screen.getByLabelText("Выбрать " + retro)).toBeChecked();
    expect(within(batch()!).getByRole("status")).toHaveAccessibleName(
      "Выбрано: 2",
    );
    key("Escape");
    expect(batch()).toBeNull();
    select(retro);
    click("Отмена");
    expect(batch()).toBeNull();
    expect(screen.getByLabelText("Выбрать " + retro)).not.toBeChecked();
  });

  it("переносит только выбранные встречи в папку и обратно", async () => {
    const api = await launch();
    const save = vi.spyOn(api, "save");
    for (const folder of ["Дизайн", "Без папки"]) {
      select(sprint);
      select(retro);
      fireEvent.change(screen.getByLabelText("Переместить в папку"), {
        target: { value: folder },
      });
      expect(batch()).toBeNull();
      await waitFor(() => expect(save).toHaveBeenCalledTimes(2));
      expect(save.mock.calls.map(([m]) => [m.title, m.folder])).toEqual(
        [sprint, retro].map((title) => [
          title,
          folder === "Без папки" ? "" : folder,
        ]),
      );
      save.mockClear();
    }
  });

  it("не отправляет группу в корзину после ошибки ожидающего сохранения", async () => {
    const api = await launch();
    const { save, reject } = delaySave(api);
    const trash = vi.spyOn(api, "trash");
    click(/^Планирование спринта/);
    fireEvent.change(screen.getByLabelText("Название встречи"), {
      target: { value: "Черновик" },
    });
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    click("Назад");
    // A successful save queued behind the failed one must not mask the error.
    click(/^Ретроспектива/);
    fireEvent.change(screen.getByLabelText("Название встречи"), {
      target: { value: "Итоги" },
    });
    click("Назад");
    select("Черновик");
    select("Итоги");
    click("В корзину");
    expect(trash).not.toHaveBeenCalled();
    await act(async () => reject(new Error("Не удалось сохранить")));
    expect(screen.getByText(/Не удалось сохранить/)).toBeVisible();
    expect(trash).not.toHaveBeenCalled();
    expect(screen.getByLabelText("Выбрать " + sprint)).toBeVisible();
    expect(screen.getByLabelText("Выбрать Итоги")).toBeVisible();
  });

  it("откатывает только папку и сообщает обо всех ошибках переноса", async () => {
    const api = await launch();
    const { save, reject } = delaySave(api);
    save.mockRejectedValueOnce(new Error("Нет доступа"));
    select(sprint);
    select(retro);
    fireEvent.change(screen.getByLabelText("Переместить в папку"), {
      target: { value: "Дизайн" },
    });
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    click(/^Планирование спринта/);
    expect(screen.getByLabelText("Папка встречи")).toHaveValue("Дизайн");
    fireEvent.change(screen.getByLabelText("Название встречи"), {
      target: { value: "Новое название" },
    });
    await act(async () => reject(new Error("Ошибка диска")));
    expect(screen.getByText(/Ошибка диска.*Нет доступа/)).toBeVisible();
    expect(screen.getByLabelText("Папка встречи")).toHaveValue("Команда");
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Новое название",
    );
  });

  it("не отменяет более поздний выбор папки", async () => {
    const api = await launch();
    const { save, reject } = delaySave(api);
    select(sprint);
    fireEvent.change(screen.getByLabelText("Переместить в папку"), {
      target: { value: "Дизайн" },
    });
    await waitFor(() => expect(save).toHaveBeenCalledTimes(1));
    click(/^Планирование спринта/);
    fireEvent.change(screen.getByLabelText("Папка встречи"), {
      target: { value: "" },
    });
    await act(async () => reject(new Error("Ошибка диска")));
    expect(screen.getByLabelText("Папка встречи")).toHaveValue("");
    expect(save).toHaveBeenCalledTimes(2);
  });

  it.each([
    { moves: ["Дизайн", ""], accepted: [false, false], expected: "Команда" },
    { moves: ["Дизайн", ""], accepted: [true, false], expected: "Дизайн" },
    {
      moves: ["Дизайн", "", "Дизайн"],
      accepted: [false, false, true],
      expected: "Дизайн",
    },
    {
      moves: ["Дизайн", "", "Дизайн"],
      accepted: [false, true, false],
      expected: "",
    },
  ])(
    "сверяет папку после цепочки переносов $accepted и сохраняет новое название",
    async ({ moves, accepted, expected }) => {
      const api = await launch();
      const persist = api.save.bind(api);
      let release!: () => void;
      const gate = new Promise<void>((resolve) => {
        release = resolve;
      });
      let index = 0;
      const save = vi
        .spyOn(api, "save")
        .mockImplementation(async (next, before) => {
          await gate;
          if (next.title === sprint && !accepted[index++])
            throw new Error("Ошибка диска");
          await persist(next, before);
        });
      click(/^Планирование спринта/);
      const folder = screen.getByLabelText("Папка встречи");
      for (const value of moves)
        fireEvent.change(folder, { target: { value } });
      const title = screen.getByLabelText("Название встречи");
      fireEvent.change(title, { target: { value: "Новый заголовок" } });
      expect(folder).toHaveValue(moves.at(-1));
      await act(async () => release());
      expect(save).toHaveBeenCalledTimes(moves.length + 1);
      expect(folder).toHaveValue(expected);
      expect(title).toHaveValue("Новый заголовок");
      expect((await api.load()).meetings[0]).toMatchObject({
        folder: expected,
        title: "Новый заголовок",
      });
    },
  );

  it("отменяет перенос в корзину всей группы одной кнопкой", async () => {
    const api = await launch();
    const before = await api.load();
    select(sprint);
    select(retro);
    click("В корзину");
    await screen.findByText("В корзине встреч · 2");
    expect(batch()).toBeNull();
    for (const title of [sprint, retro])
      expect(screen.queryByLabelText("Выбрать " + title)).toBeNull();
    click("Отменить");
    for (const title of [sprint, retro])
      expect(
        await screen.findByLabelText("Выбрать " + title),
      ).not.toBeChecked();
    expect((await api.load()).meetings).toEqual(
      expect.arrayContaining(before.meetings),
    );
  });

  it("продолжает восстановление после ошибки и повторяет отмену только для оставшихся", async () => {
    const api = await launch();
    const restore = vi
      .spyOn(api, "restore")
      .mockRejectedValueOnce(new Error("Ошибка диска"));
    select(sprint);
    select(retro);
    click("В корзину");
    await screen.findByText("В корзине встреч · 2");
    click("Отменить");
    await screen.findByText(/Не удалось восстановить встреч · 1/);
    expect(screen.getByLabelText("Выбрать " + sprint)).toBeVisible();
    expect(screen.queryByLabelText("Выбрать " + retro)).toBeNull();
    click("Отменить");
    await screen.findByLabelText("Выбрать " + retro);
    expect(restore.mock.calls).toEqual([["4"], ["demo"], ["4"]]);
    expect(screen.queryByText(/Не удалось восстановить/)).toBeNull();
  });

  it("при частичной ошибке показывает результат и отменяет только выполненный перенос", async () => {
    const api = await launch();
    const trash = api.trash;
    vi.spyOn(api, "trash")
      .mockImplementationOnce(trash)
      .mockRejectedValueOnce(new Error("Ошибка диска"));
    const restore = vi.spyOn(api, "restore");
    select(sprint);
    select(retro);
    click("В корзину");
    await screen.findByText(/В корзине встреч · 1.*Ошибка диска/);
    expect(screen.queryByLabelText("Выбрать " + sprint)).toBeNull();
    expect(screen.getByLabelText("Выбрать " + retro)).toBeInTheDocument();
    click("Отменить");
    await screen.findByLabelText("Выбрать " + sprint);
    expect(restore).toHaveBeenCalledExactlyOnceWith("demo");
  });
});
