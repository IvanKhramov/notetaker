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
