import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { preview } from "./api/preview";
import { nativeBridge } from "./api/native";

beforeEach(() => {
  localStorage.clear();
});

const click = (name: string) =>
  fireEvent.click(screen.getByRole("button", { name }));
async function launch(api = preview(), welcome = false) {
  render(<App backend={api} />);
  await screen.findByText("Быстрый старт");
  if (!welcome) click("Начать");
  return api;
}
it("never persists calendar secrets, purges legacy entries and invalidates pending reads on disable", async () => {
  const event = {
    title: "SecretBoard",
    url: "https://calendar.invalid/private-token",
    time: "12:00",
  };
  localStorage.setItem("notetaker.calendar.cache", JSON.stringify([event]));
  const spy = vi.spyOn(Storage.prototype, "setItem");
  const invoke = vi.fn(
    async (cmd: string) =>
      ({
        calendar_events: [event],
        list_meeting_entries: [],
        list_folders: [],
        list_sources: [],
        list_audio_devices: [],
        preferences: { providers: [], calendar: true },
      })[cmd],
  );
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  try {
    const api = nativeBridge();
    expect(localStorage.getItem("notetaker.calendar.cache")).toBeNull();
    await api.calendar!();
    expect((await api.load()).calendar).toEqual([event]);
    const pending = api.calendar!();
    await api.preferences({
      name: "A",
      dark: false,
      calendar: false,
      calendarIgnored: [event.title],
      provider: "",
      onboarded: true,
    });
    expect(await pending).toEqual([]);
    await api.preferences({
      name: "A",
      dark: false,
      calendar: true,
      provider: "",
      onboarded: true,
    });
    expect((await api.load()).calendar).toEqual([]);
    expect(JSON.stringify(spy.mock.calls)).not.toMatch(
      /SecretBoard|private-token/,
    );
  } finally {
    vi.unstubAllGlobals();
    spy.mockRestore();
  }
});
it("shows readiness details, missing size and live cancellable progress", async () => {
  const api = preview();
  api.diagnostics = async () => ({
    privacy: [],
    ready: [
      { label: "Диск", ready: false, kind: "error", detail: "Мало места" },
      { label: "Микрофон", ready: true },
    ],
  });
  let done!: () => void;
  api.download = (update) =>
    new Promise((resolve) => {
      done = resolve;
      update({ percent: 37 });
    });
  api.cancelDownload = vi.fn(async () => done());
  await launch(api, true);
  expect(await screen.findByText("Мало места")).toBeVisible();
  expect(screen.getByText("Ошибка")).toBeVisible();
  expect(screen.getByText("Готово")).toBeVisible();
  expect(screen.getByText(/Нужно скачать 96 МБ/)).toBeVisible();
  click("Скачать модели");
  expect(await screen.findByRole("progressbar")).toHaveValue(37);
  click("Отмена");
  await screen.findByText("Скачать модели");
  expect(api.cancelDownload).toHaveBeenCalledOnce();
});
it("uses folder preflight and submits user template IDs", async () => {
  const api = preview();
  api.templates = async () => [
    { id: "retro", name: "Ретро", description: "", builtin: false },
  ];
  api.preflight = vi.fn(async ({ folder }) => ({
    effective_mode: folder === "Дизайн" ? "local" : "hybrid",
    warnings: ["Проверено"],
    locked_by_policy: ["mode"],
  }));
  const create = vi.spyOn(api, "create");
  await launch(api);
  fireEvent.click(await screen.findByText(/Толк · Команда/));
  expect(screen.getByLabelText("Шаблон")).toHaveValue("retro");
  fireEvent.change(screen.getByLabelText("Папка записи"), {
    target: { value: "Дизайн" },
  });
  await screen.findByText(/Толк · Дизайн · Local/);
  expect(screen.getByText("Задано политикой организации")).toBeVisible();
  click("Записать");
  await screen.findByText("Пауза");
  expect(create.mock.calls[0][0]).toMatchObject({
    folder: "Дизайн",
    template: "retro",
  });
});
it("keeps auto-upload off until explicit disclosure approval", async () => {
  const api = await launch();
  const save = vi.spyOn(api, "cloudSaveTarget");
  click("Настройки");
  click("Подключения");
  click("Подключить Яндекс Диск");
  const toggle = await screen.findByLabelText("Выгружать автоматически");
  fireEvent.click(toggle);
  await screen.findByRole("dialog", { name: /Проверка выгрузки/ });
  expect(screen.getByText(/Local · включено/)).toBeVisible();
  click("Отмена");
  expect(save).not.toHaveBeenCalled();
  expect(toggle).not.toBeChecked();
  fireEvent.click(toggle);
  fireEvent.click(
    await screen.findByRole("button", { name: "Включить автовыгрузку" }),
  );
  expect(save).toHaveBeenCalledWith(
    expect.objectContaining({ auto_upload: true }),
  );
  const localToggle = screen.getByLabelText("Включая Local-встречи");
  fireEvent.click(localToggle);
  await screen.findByRole("dialog", { name: /Проверка выгрузки/ });
  fireEvent.click(
    await screen.findByRole("button", { name: "Разрешить выгрузку Local" }),
  );
  expect(save).toHaveBeenCalledWith(
    expect.objectContaining({ include_local: true }),
  );
});
it("mutes independently and confirms discard after fifteen seconds", async () => {
  const api = await launch();
  const status = api.status.bind(api);
  api.status = async () => {
    const r = await status();
    return r && { ...r, elapsed: 16 };
  };
  const discard = vi.spyOn(api, "discard"),
    pause = vi.spyOn(api, "pause");
  click("Записать");
  await screen.findByText("Выключить микрофон");
  click("Выключить микрофон");
  await screen.findByText("Включить микрофон");
  expect(pause).not.toHaveBeenCalled();
  click("Отменить запись");
  click("Оставить запись");
  expect(discard).not.toHaveBeenCalled();
  click("Отменить запись");
  click("Удалить запись");
  await waitFor(() => expect(discard).toHaveBeenCalledOnce());
});
it("merges a speaker, supports undo, and exports TXT and microphone WAV", async () => {
  const api = await launch(preview(), true);
  const undo = vi.spyOn(api, "undoMerge"),
    txt = vi.spyOn(api, "exportText"),
    wav = vi.spyOn(api, "exportWav");
  click("Посмотреть пример встречи");
  await screen.findByLabelText("Название встречи");
  click("Экспорт");
  click("TXT");
  await waitFor(() => expect(txt).toHaveBeenCalledWith("demo", "txt"));
  const download = vi
    .spyOn(HTMLAnchorElement.prototype, "click")
    .mockImplementation(() => {});
  for (const [label, format] of [
    ["HTML-отчёт (печать / PDF)", "html"],
    ["Obsidian Markdown", "obsidian"],
  ]) {
    click("Экспорт");
    click(label);
    await waitFor(() => expect(txt).toHaveBeenCalledWith("demo", format));
  }
  expect(download).toHaveBeenCalledTimes(2);
  click("Экспорт");
  click("Я");
  expect(wav).toHaveBeenCalledWith("demo", "mic");
  click("Транскрипт");
  click("Спикер 3");
  const input = screen.getByLabelText("Имя спикера");
  fireEvent.change(input, { target: { value: "Анна Лебедева" } });
  fireEvent.blur(input);
  await screen.findByText("Спикеры объединены");
  click("Отменить");
  await screen.findByRole("button", { name: "Спикер 3" });
  expect(undo).toHaveBeenCalledOnce();
});
it("generates an offline follow-up only on request, copies it and resets on format change", async () => {
  const api = await launch(preview(), true);
  const generate = vi.spyOn(api, "generateFollowup");
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", {
    value: { writeText },
    configurable: true,
  });
  try {
    click("Посмотреть пример встречи");
    await screen.findByLabelText("Название встречи");
    click("Форматы копирования");
    click("Follow-up");
    const format = screen.getByLabelText("Формат follow-up");
    fireEvent.change(format, { target: { value: "actions" } });
    expect(generate).not.toHaveBeenCalled();
    click("Сформировать");
    const draft = await screen.findByLabelText("Черновик follow-up");
    expect(generate).toHaveBeenCalledWith("demo", "actions", true);
    expect((draft as HTMLTextAreaElement).value).toContain(
      "Подготовить макеты",
    );
    click("Копировать");
    expect(writeText).toHaveBeenCalledWith(
      (draft as HTMLTextAreaElement).value,
    );
    fireEvent.change(format, { target: { value: "brief" } });
    expect(screen.queryByLabelText("Черновик follow-up")).toBeNull();
    generate.mockRejectedValueOnce("Нет локальной модели");
    click("Сформировать");
    expect(await screen.findByRole("alert")).toHaveTextContent(
      "Нет локальной модели",
    );
    expect(generate).toHaveBeenCalledWith("demo", "brief", false);
  } finally {
    Reflect.deleteProperty(navigator, "clipboard");
  }
});

it("inserts watched imports once and unsubscribes when the library closes", async () => {
  const api = preview();
  const data = await api.load();
  data.preferences.onboarded = true;
  const stop = vi.fn();
  let receive!: (id: string) => void;
  api.onMeetingImported = async (handler) => {
    receive = handler;
    return stop;
  };
  const imported = { ...data.meetings[0], id: "auto", title: "Из папки" };
  const get = vi.spyOn(api, "getMeeting").mockResolvedValue(imported);
  const app = render(<App backend={api} />);
  await screen.findByText("Встречи", { selector: "h1" });
  await act(async () => {
    receive("auto");
    receive("auto");
  });
  expect(get).toHaveBeenCalledWith("auto");
  expect(screen.getAllByTitle("Из папки")).toHaveLength(1);
  app.unmount();
  await waitFor(() => expect(stop).toHaveBeenCalledOnce());
});
it("imports multiple native paths in one batch and warns about Local URLs", async () => {
  const api = preview();
  api.pickImportFiles = async () => ["/a.wav", "/b.mp4"];
  api.preflight = async () => ({
    effective_mode: "local",
    warnings: [],
    locked_by_policy: [],
  });
  const batch = vi.spyOn(api, "importMedia");
  await launch(api);
  click("Импортировать запись…");
  click("Выбрать файлы");
  await screen.findByText("/a.wav");
  click("По ссылке (YouTube / VK / Rutube / Диск)");
  expect(screen.getByText(/потребуется сеть/)).toBeVisible();
  click("Файлы");
  click("Импортировать");
  await waitFor(() => expect(batch).toHaveBeenCalledOnce());
  expect(batch.mock.calls[0][0]).toMatchObject({
    sources: ["/a.wav", "/b.mp4"],
    mode: "local",
    autoSummary: false,
  });
  await act(async () => {
    await batch.mock.results[0].value;
  });
});
it("caches quick views without saving over the original summary", async () => {
  const api = await launch(preview(), true);
  const quick = vi.spyOn(api, "quick"),
    save = vi.spyOn(api, "save");
  click("Посмотреть пример встречи");
  await screen.findByLabelText("Название встречи");
  const tab = (name: string) =>
    fireEvent.click(screen.getByRole("tab", { name }));
  tab("Кратко");
  await screen.findByRole("button", { name: "Копировать" });
  tab("Конспект");
  tab("Кратко");
  expect(quick).toHaveBeenCalledOnce();
  expect(quick).toHaveBeenCalledWith("demo", "brief");
  expect(save).not.toHaveBeenCalled();
});
it("requires a successful test for the exact ICS URL before saving", async () => {
  const api = await launch();
  const add = vi.spyOn(api, "addFeed");
  click("Настройки");
  click("Подключения");
  const url = screen.getByLabelText("Ссылка ICS");
  fireEvent.change(screen.getByLabelText("Название календаря"), {
    target: { value: "Работа" },
  });
  fireEvent.change(url, {
    target: { value: "https://calendar.invalid/first" },
  });
  click("Проверить");
  await screen.findByText("Проверено");
  fireEvent.change(url, {
    target: { value: "https://calendar.invalid/second" },
  });
  expect(
    screen.getByRole("button", { name: "Добавить календарь" }),
  ).toBeDisabled();
  click("Проверить");
  await screen.findByText("Проверено");
  click("Добавить календарь");
  await waitFor(() =>
    expect(add).toHaveBeenCalledWith(
      "Работа",
      "https://calendar.invalid/second",
    ),
  );
  expect(JSON.stringify(localStorage)).not.toContain("calendar.invalid");
});
it("routes native commands with the backend payload keys", async () => {
  const invoke = vi.fn(async (_cmd: string, _args: unknown) => undefined);
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  try {
    const api = nativeBridge();
    await api.pickImportFiles!();
    await api.preflight({ folder: "team", app: "Zoom", template: "retro" });
    await api.saveCalls(true, ["Zoom"]);
    await api.saveHotkeys({
      hotkey: "a",
      recap_hotkey: "b",
      bookmark_hotkey: "c",
    });
    await api.renameSpeaker("id", "speaker-id", "Иван");
    await api.undoMerge("id", "token");
    await api.exportWav("id", "mic", "/a.wav");
    await api.exportText("id", "txt", "/a.txt");
    await api.disclosure("target");
    expect(invoke.mock.calls.map(([cmd, args]) => [cmd, args])).toEqual([
      ["pick_import_files", {}],
      [
        "preflight_recording",
        { folder: "team", app: "Zoom", template: "retro" },
      ],
      ["save_call_detection", { detectCalls: true, autoRecordApps: ["Zoom"] }],
      ["save_hotkeys", { hotkey: "a", recapHotkey: "b", bookmarkHotkey: "c" }],
      [
        "rename_or_merge_speaker",
        { id: "id", speakerId: "speaker-id", name: "Иван" },
      ],
      ["undo_speaker_merge", { id: "id", undoToken: "token" }],
      ["export_meeting_wav", { id: "id", channel: "mic", destPath: "/a.wav" }],
      ["export_meeting", { id: "id", format: "txt", destPath: "/a.txt" }],
      ["cloud_preview_sync", { targetId: "target" }],
    ]);
  } finally {
    vi.unstubAllGlobals();
  }
});
