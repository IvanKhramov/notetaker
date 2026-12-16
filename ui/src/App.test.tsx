import {
  act,
  fireEvent,
  render,
  screen,
  within,
  waitFor,
} from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { preview } from "./api/preview";
import { day } from "./model";

const button = (name: string | RegExp) => {
  const direct = screen.queryAllByText(name, { selector: "button" });
  if (direct.length === 1) return direct[0];
  return screen.getByRole("button", { name });
};
const click = (name: string | RegExp) => fireEvent.click(button(name));
const field = (name: string) => screen.getByLabelText(name);
const type = (input: HTMLElement, value: string) =>
  fireEvent.change(input, { target: { value } });
const shortcut = (key: string) =>
  fireEvent.keyDown(document, { key, ctrlKey: true });
const writeText = vi.fn(async (_s: string) => {});
async function start(welcome = false) {
  localStorage.clear();
  const api = preview();
  Object.defineProperty(navigator, "clipboard", {
    value: { writeText },
    configurable: true,
  });
  writeText.mockClear();
  render(<App backend={api} />);
  await screen.findByText("Быстрый старт");
  if (!welcome) {
    click("Начать");
    await screen.findByText("Встречи", { selector: "h1" });
  }
  return api;
}
async function example() {
  await start(true);
  click("Посмотреть пример встречи");
  await screen.findByLabelText("Название встречи");
}
describe("Библиотека", () => {
  it("репетиция длится пять секунд, сохраняет имя и открывает демо", async () => {
    await start(true);
    vi.useFakeTimers();
    click(/Проверить звук/);
    act(() => vi.advanceTimersByTime(2000));
    expect(button("Осталось 3 с")).toBeDisabled();
    act(() => vi.advanceTimersByTime(3000));
    expect(screen.getByText(/Репетиция завершена/)).toBeVisible();
    type(field("Ваше имя"), "Саша");
    click("Начать");
    shortcut(",");
    expect(field("Ваше имя")).toHaveValue("Саша");
  });
  it("сужает поиск по папке, расширяет область и переходит к реплике", async () => {
    await start();
    click(/^Дизайн /);
    shortcut("k");
    type(field("Поиск по встречам"), "воронку");
    expect(screen.queryByText("Ближайшие встречи")).toBeNull();
    click("Искать во всей библиотеке");
    expect(screen.getByText("воронку").tagName).toBe("MARK");
    click(/Планирование спринта.*Транскрипт/);
    expect(field("Позиция аудио")).toHaveValue("44");
  });
  it("выбирает диапазон с Shift и переносит в новую папку", async () => {
    await start();
    const boxes = screen.getAllByRole("checkbox");
    fireEvent.click(boxes[0]);
    fireEvent.click(boxes[2], { shiftKey: true });
    expect(screen.getByText("Выбрано · 3")).toBeVisible();
    fireEvent.click(screen.getByText("Новая папка"));
    type(field("Название папки"), "Архив");
    click("Создать");
    click("Архив 3");
    expect(screen.getAllByRole("checkbox")).toHaveLength(3);
  });
  it("вставляет только выбранные пункты брифа", async () => {
    await start();
    fireEvent.click(screen.getAllByText("Подготовиться")[0]);
    fireEvent.click(
      within(screen.getByRole("dialog")).getAllByRole("checkbox")[1],
    );
    click(/Вставить в заметки/);
    expect(await screen.findByLabelText("Мои заметки")).toHaveTextContent(
      "Подготовить макеты",
    );
    expect(field("Мои заметки")).not.toHaveTextContent("Проверить аналитику");
  });
  it("собирает итог из двух независимо выбранных фрагментов", async () => {
    await start();
    click("Конфликт синхронизации");
    fireEvent.click(screen.getAllByText("Их")[0]);
    fireEvent.click(screen.getAllByText("Оба")[1]);
    expect(field("Итог")).toHaveTextContent("сохранить подсказку");
    expect(field("Итог")).toHaveTextContent("Собрать отзывы");
    expect(field("Итог")).toHaveTextContent("Согласовать цвета");
    click("Сохранить результат");
    expect(screen.queryByText("Конфликт синхронизации")).toBeNull();
  });
});
describe("Документ", () => {
  it("переключает аудиоканалы с сохранением позиции, скорости и паузы", async () => {
    const api = await start(true);
    const load = vi.spyOn(api, "meetingAudio").mockResolvedValue(new Blob());
    const play = vi
      .spyOn(HTMLMediaElement.prototype, "play")
      .mockResolvedValue();
    vi.spyOn(HTMLMediaElement.prototype, "pause").mockImplementation(() => {});
    vi.spyOn(HTMLMediaElement.prototype, "readyState", "get").mockReturnValue(
      1,
    );
    const revoke = vi.fn();
    vi.stubGlobal(
      "URL",
      class extends URL {
        static createObjectURL = () => "blob:" + load.mock.calls.length;
        static revokeObjectURL = revoke;
      },
    );
    try {
      click("Посмотреть пример встречи");
      await screen.findByLabelText("Название встречи");
      click("Источник");
      await act(async () => click(/К реплике/));
      const channels = within(field("Аудиоканал"));
      const player = () => document.querySelector("audio")!;
      const option = (name: string) => channels.getByRole("button", { name });
      expect(option("Все")).toHaveAttribute("aria-pressed", "true");
      expect(load).toHaveBeenLastCalledWith("demo", "all");
      fireEvent.loadedMetadata(player());
      expect(player().currentTime).toBe(12);
      click("1x");
      click("Воспроизвести");
      player().currentTime = 27.25;
      await act(async () => fireEvent.click(option("Собеседники")));
      expect(load).toHaveBeenLastCalledWith("demo", "system");
      expect(revoke).toHaveBeenCalledWith("blob:1");
      expect(option("Собеседники")).toHaveAttribute("aria-pressed", "true");
      fireEvent.loadedMetadata(player());
      expect(player().currentTime).toBe(27.25);
      expect(player().playbackRate).toBe(1.5);
      expect(play).toHaveBeenCalledTimes(2);
      click("Пауза аудио");
      await act(async () => fireEvent.click(option("Я")));
      expect(load).toHaveBeenLastCalledWith("demo", "mic");
      expect(option("Я")).toHaveAttribute("aria-pressed", "true");
      fireEvent.loadedMetadata(player());
      expect(player().currentTime).toBe(27.25);
      expect(play).toHaveBeenCalledTimes(2);
      await act(async () => fireEvent.click(option("Все")));
      expect(load).toHaveBeenLastCalledWith("demo", "all");
      fireEvent.loadedMetadata(player());
      expect(player().currentTime).toBe(27.25);
      click("Закрыть транскрипт");
      expect(revoke).toHaveBeenCalledTimes(4);
    } finally {
      vi.restoreAllMocks();
      vi.unstubAllGlobals();
    }
  });
  it("меняет исходную задачу в объединённом документе и обновляет счётчик", async () => {
    await example();
    expect(button("Задачи 3")).toBeVisible();
    fireEvent.click(within(field("Конспект")).getAllByRole("checkbox")[0]);
    expect(button("Задачи 2")).toBeVisible();
    fireEvent.click(within(field("Конспект")).getAllByRole("checkbox")[0]);
    expect(button("Задачи 3")).toBeVisible();
    type(field("Режим документа"), "Править мои заметки");
    expect(field("Мои заметки")).toHaveAttribute("contenteditable", "true");
    expect(screen.getByRole("toolbar")).toBeVisible();
    click("Удалить Программа беты.pdf");
    expect(screen.queryByText("Программа беты.pdf")).toBeNull();
  });
  it("открывает источник, редактирует реплику отдельно от выбора и управляет плеером", async () => {
    await example();
    click("Источник");
    click(/К реплике/);
    expect(field("Позиция аудио")).toHaveValue("12");
    click("00:27");
    expect(field("Позиция аудио")).toHaveValue("27");
    click("1x");
    expect(button("1.5x")).toBeVisible();
    fireEvent.click(field("Выбрать реплику 00:27"));
    expect(field("Выбрать реплику 00:27")).toBeChecked();
    click(/Согласен. Измерим/);
    type(field("Текст реплики"), "Исправленный текст");
    fireEvent.blur(field("Текст реплики"));
    expect(button("Исправленный текст")).toBeVisible();
    click("Спикер 3");
    type(field("Имя спикера"), "Антон");
    fireEvent.blur(field("Имя спикера"));
    expect(screen.getByText("Без имени · 0")).toBeVisible();
  });
  it("ищет в документе, меняет формат копирования, отменяет замену шаблона", async () => {
    await example();
    shortcut("f");
    type(field("Найти в документе"), "участник");
    expect(screen.getByText("1 из 2")).toBeVisible();
    click("Следующее");
    expect(screen.getByText("2 из 2")).toBeVisible();
    fireEvent.keyDown(document, { key: "Escape" });
    click("Форматы копирования");
    click("Решения и задачи");
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining("Решили"));
    click("Шаблон");
    click("Сравнить");
    fireEvent.click(await screen.findByText("Применить новый"));
    expect(field("Конспект")).toHaveTextContent("Кратко");
    click("Вернуть прежний");
    expect(field("Конспект")).not.toHaveTextContent("Кратко");
  });
  it("переименовывает, отправляет в корзину и восстанавливает", async () => {
    await example();
    type(field("Название встречи"), "Утро");
    click("Ещё");
    click("В корзину");
    fireEvent.click(await screen.findByText("Отменить"));
    expect(await screen.findByLabelText("Название встречи")).toHaveValue(
      "Утро",
    );
  });
});
describe("Обзор и запись", () => {
  it("создаёт и правит задачу, открывает источник", async () => {
    await start();
    click("Задачи 3");
    type(field("Новая задача"), "Написать отчёт");
    click("Добавить");
    expect(button("Задачи 4")).toBeVisible();
    const row = field("Написать отчёт").parentElement!;
    const owner = within(row).getByLabelText("Ответственный");
    type(owner, "Ольга");
    fireEvent.blur(owner);
    fireEvent.click(within(row).getByLabelText("Открыть источник"));
    expect(field("Конспект")).toHaveTextContent("Ольга");
  });
  it("фильтрует дайджест с включёнными границами и помечает устаревший", async () => {
    await start();
    click("Дайджест");
    type(field("С"), day());
    expect(screen.getByText("Встреч · 2")).toBeVisible();
    click("Сформировать");
    click("Копировать");
    expect(writeText).toHaveBeenCalledWith(
      expect.stringContaining("## Планирование"),
    );
    type(field("С"), day(-1));
    expect(button("Копировать")).toBeDisabled();
    expect(screen.getByRole("alert")).toHaveTextContent("изменились");
  });
  it("разделяет просмотр и активацию, оставляет доступ к приватности и теме", async () => {
    await start();
    click("Настройки");
    click("Подключения");
    type(field("Провайдер AI"), "OpenAI");
    expect(screen.getByText("Активен · Локальная модель")).toBeVisible();
    click("Активировать");
    click("Сменить тему");
    expect(screen.getByText("Активен · OpenAI")).toBeVisible();
    expect(document.querySelector(".app")).toHaveAttribute(
      "data-theme",
      "dark",
    );
    click("Основные");
    expect(screen.getByText("Как обрабатываются данные")).toBeVisible();
  });
  it("сохраняет историю чата по области, поддерживает рецепты, повтор и буквальный ввод", async () => {
    const api = await start();
    const ask = vi.spyOn(api, "ask");
    shortcut("j");
    type(field("Спросить"), "/");
    click(/\/задачи/);
    expect((await screen.findByText("Открытые задачи")).tagName).toBe("STRONG");
    click("Повторить");
    expect(ask).toHaveBeenCalledTimes(2);
    type(field("Спросить"), "/решения");
    fireEvent.keyDown(field("Спросить"), { key: "Escape" });
    click("Отправить");
    expect(ask.mock.calls.at(-1)?.[0]).toBe("/решения");
    click("Команда 4");
    shortcut("j");
    expect(screen.queryByText("/решения")).toBeNull();
    click("Чат");
    expect(screen.getByText("/решения")).toBeVisible();
  });
  it("управляет записью из настроек и возвращается к этапам обработки", async () => {
    await start();
    click(/Толк · Команда/);
    type(field("Микрофон"), "USB-гарнитура");
    click("Записать");
    await screen.findByText("Пауза");
    click("Настройки");
    click("Пауза");
    await screen.findByText("Продолжить");
    click("Плавающий индикатор");
    expect(screen.getAllByText("Продолжить")).toHaveLength(2);
    click("Плавающий индикатор");
    click("Продолжить");
    await screen.findByText("Пауза");
    click("К записи");
    click("Стоп");
    await waitFor(() =>
      expect(screen.getByText("Аудио сохранено")).toBeVisible(),
    );
  });
  it("показывает человека и контекст серии, сворачивает меню", async () => {
    await example();
    click("Анна Лебедева");
    expect(screen.getByText("← Все участники")).toBeVisible();
    click("Серии");
    fireEvent.click(screen.getAllByText("Подготовиться")[0]);
    expect(screen.getByRole("dialog")).toBeVisible();
    click("Закрыть");
    shortcut("\\");
    expect(screen.queryByRole("navigation")).toBeNull();
  });
  it("поддерживает кнопки Назад/Вперёд, боковые кнопки мыши и Alt+стрелки", async () => {
    await start();
    fireEvent.click(screen.getByText("Ретроспектива"));
    await screen.findByLabelText("Название встречи");
    click("Назад");
    await screen.findByText("Встречи", { selector: "h1" });
    click("Вперёд по истории");
    await screen.findByLabelText("Название встречи");
    fireEvent.mouseUp(window, { button: 3 });
    await screen.findByText("Встречи", { selector: "h1" });
    fireEvent.mouseUp(window, { button: 4 });
    await screen.findByLabelText("Название встречи");
    fireEvent.keyDown(window, { key: "ArrowLeft", altKey: true });
    await screen.findByText("Встречи", { selector: "h1" });
    fireEvent.keyDown(window, { key: "ArrowRight", altKey: true });
    await screen.findByLabelText("Название встречи");
  });
  it("позволяет свернуть и развернуть ближайшие встречи из календаря", async () => {
    await start();
    const toggle = button(/Ближайшие встречи/);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getAllByText("Подготовиться").length).toBeGreaterThan(0);
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByText("Подготовиться")).toBeNull();
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(screen.getAllByText("Подготовиться").length).toBeGreaterThan(0);
  });
  it("скрывает встречу из календаря по кнопке «Не записывать» с отменой и настройкой правил", async () => {
    await start();
    const ignoreBtn = screen.getByRole("button", {
      name: /Не записывать «Планирование спринта»/,
    });
    fireEvent.click(ignoreBtn);
    expect(
      screen.queryByRole("button", {
        name: /Не записывать «Планирование спринта»/,
      }),
    ).toBeNull();
    fireEvent.click(button("Отменить"));
    expect(
      screen.getByRole("button", {
        name: /Не записывать «Планирование спринта»/,
      }),
    ).toBeInTheDocument();
    fireEvent.click(
      screen.getByRole("button", {
        name: /Не записывать «Планирование спринта»/,
      }),
    );
    fireEvent.click(button("Настройки"));
    fireEvent.click(button("Подключения"));
    expect(screen.getByText("Планирование спринта")).toBeInTheDocument();
    const input = screen.getByLabelText("Исключить встречу из календаря");
    fireEvent.change(input, { target: { value: "Duty" } });
    fireEvent.click(button("Добавить"));
    expect(screen.getByText("Duty")).toBeInTheDocument();
    fireEvent.click(
      screen.getByRole("button", { name: "Удалить исключение «Duty»" }),
    );
    expect(screen.queryByText("Duty")).toBeNull();
  });
  it("удаляет аудиозапись встречи без потери конспекта и меняет срок хранения аудио", async () => {
    await start();
    fireEvent.click(button(/^Планирование спринта/));
    await screen.findByLabelText("Название встречи");
    fireEvent.click(button("Ещё"));
    fireEvent.click(button("Удалить аудиозапись"));
    expect(screen.getByText("Удалить аудиозапись?")).toBeInTheDocument();
    fireEvent.click(button("Удалить аудио"));
    await screen.findByText(/Аудиозапись удалена/);
    fireEvent.click(button("Ещё"));
    expect(screen.queryByText("Удалить аудиозапись")).toBeNull();

    fireEvent.click(button("Настройки"));
    fireEvent.click(button("Хранилище и приватность"));
    const retention = screen.getByLabelText("Хранение аудиозаписей");
    fireEvent.change(retention, { target: { value: "0" } });
    await screen.findByText(/удаляется после успешной расшифровки/);
    fireEvent.change(retention, { target: { value: "forever" } });
    await screen.findByText(/без ограничения срока/);
  });
  it("удаляет встречи прямо из списка и массово с отменой", async () => {
    await start();
    fireEvent.click(
      screen.getByRole("button", { name: "В корзину: Ретроспектива" }),
    );
    await screen.findByText("Встреча в корзине");
    expect(screen.queryByText("Ретроспектива")).toBeNull();
    fireEvent.click(button("Отменить"));
    await screen.findByText("Ретроспектива");

    fireEvent.click(screen.getByLabelText("Выбрать Ретроспектива"));
    fireEvent.click(screen.getByLabelText("Выбрать Планирование спринта"));
    fireEvent.click(button("В корзину"));
    await screen.findByText("В корзине встреч · 2");
    expect(screen.queryByText("Ретроспектива")).toBeNull();
    fireEvent.click(button("Отменить"));
    await screen.findByText("Ретроспектива");
  });
  it("показывает кнопку «Создать конспект» для встречи без конспекта и создаёт его по клику", async () => {
    await start();
    fireEvent.click(screen.getAllByText("Подготовиться")[0]);
    const dialog = await screen.findByRole("dialog");
    fireEvent.click(within(dialog).getAllByRole("checkbox")[0]);
    fireEvent.click(within(dialog).getByRole("button", { name: /Вставить в заметки/ }));
    await screen.findByLabelText("Название встречи");
    const gen = await screen.findByRole("button", { name: "Создать конспект" });
    fireEvent.click(gen);
    await screen.findByText("Конспект создан");
    expect(screen.queryByRole("button", { name: "Создать конспект" })).toBeNull();
  });
  it("позволяет сразу начать запись встречи из календаря без открытия ссылки", async () => {
    await start();
    fireEvent.click(
      screen.getByRole("button", { name: "Записать «Планирование спринта»" }),
    );
    await screen.findByText("Пауза");
    expect(screen.getByLabelText("Название встречи")).toHaveValue(
      "Планирование спринта",
    );
  });
  it("подключает Яндекс Диск и Google Drive, переключает галочки выгрузки и запускает синк", async () => {
    await start();
    fireEvent.click(button("Настройки"));
    fireEvent.click(button("Подключения"));
    fireEvent.click(button("Подключить Яндекс Диск"));
    await screen.findByText(/Яндекс Диск \(user@yandex\.ru\)/);
    fireEvent.click(button("Подключить Google Drive"));
    await screen.findByText(/Google Drive \(user@gmail\.com\)/);

    const allToggles = screen.getAllByLabelText("Выгружать всё");
    expect(allToggles.length).toBe(2);
    expect(allToggles[0]).not.toBeChecked();
    fireEvent.click(allToggles[0]);
    expect(allToggles[0]).toBeChecked();
    const audioBoxes = screen.getAllByLabelText(/Аудиозаписи/);
    expect(audioBoxes[0]).toBeChecked();
    fireEvent.click(audioBoxes[0]);
    expect(allToggles[0]).not.toBeChecked();

    fireEvent.click(button("Выгрузить всё сейчас"));
    await screen.findByText(/Выгрузка завершена/);
  });
  it("настраивает отдельную модель анализа и анализирует встречу с вопросами другой нейронкой", async () => {
    await start();
    fireEvent.click(button("Настройки"));
    fireEvent.click(button("Подключения"));
    const analysisSelect = screen.getByLabelText(
      "Провайдер для сценария «Анализ (другая нейронка)»",
    );
    fireEvent.change(analysisSelect, { target: { value: "OpenAI" } });
    await screen.findByText("Сценарий AI сохранён");

    fireEvent.click(button("Встречи"));
    fireEvent.click(button(/^Планирование спринта/));
    await screen.findByLabelText("Название встречи");
    fireEvent.click(button("Анализ другой моделью"));
    const dialog = await screen.findByRole("dialog");
    expect(
      within(dialog).getByLabelText("Вопросы и чат"),
    ).toBeChecked();
    fireEvent.click(within(dialog).getByRole("button", { name: "Запустить анализ" }));
    await screen.findByText(/Анализ сохранён/);
    expect(within(dialog).getByText(/Анализ \(OpenAI\)/)).toBeInTheDocument();
  });
});
