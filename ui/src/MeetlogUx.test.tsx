import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { preview } from "./api/preview";
import {
  browserBridgeStatus,
  extractBrowserExtension,
  installBrowserBridge,
  saveBrowserExtensionZip,
} from "./api/meetlog";
import type {
  ReplayReport,
  RuntimeInvariants,
  SummaryVerification,
} from "./api/meetlog";

const healthy = { healthy: true, summary: "Всё в порядке", issues: [] };
const warning: RuntimeInvariants = {
  healthy: false,
  summary: "Проверьте настройки записи",
  issues: [
    {
      code: "mic",
      severity: "warning",
      title: "Микрофон недоступен",
      detail: "Гарнитура отключена",
      action_hint: "Выберите встроенный микрофон",
    },
    { code: "models", severity: "info", title: "Модели загружены", detail: "" },
  ],
};
const verification: SummaryVerification = {
  version: 1,
  verified_at: "2026-12-01",
  pipeline: "test",
  destination_fingerprint: "summary",
  total_paragraphs: 7,
  verified_paragraphs: 5,
  flagged_paragraphs: 2,
  ungrounded_tokens: ["Grafana", "Loki"],
  respelled_terms: [
    { original: "Deckhouze", replacement: "Deckhouse", similarity: 0.88 },
  ],
  warnings: ["Сверьте название проекта"],
};
const report: ReplayReport = {
  meetings_scanned: 6,
  meetings_updated: 1,
  segments_updated: 3,
  edited_segments_preserved: 2,
  reindexed: true,
};

async function launch(responses?: Record<string, unknown>) {
  const api = preview();
  const library = await api.load();
  library.preferences.onboarded = true;
  const invoke = vi.fn(async (name: string) => {
    if (responses?.[name] instanceof Error) throw responses[name];
    if (responses && name in responses) return responses[name];
    if (name === "runtime_invariants") return healthy;
    if (name === "summary_verification") return null;
    return [];
  });
  if (responses) vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  await act(async () => {
    render(<App backend={api} />);
  });
  return { api, library, invoke };
}

const button = (name: string | RegExp) => screen.getByRole("button", { name });
const click = (name: string | RegExp) => fireEvent.click(button(name));
const openMeeting = () => click(/^Планирование спринта/);
function vocabulary() {
  click("Настройки");
  click("Словарь");
}
const allMeetings = "Применить ко всем встречам";
const singleMeeting = "Пересобрать по словарю";
afterEach(() => vi.unstubAllGlobals());

describe("Состояние приложения", () => {
  it("скрывает штатное состояние, показывает причину и подсказку, снимает предупреждение после проверки", async () => {
    vi.useFakeTimers();
    const responses: Record<string, unknown> = { runtime_invariants: healthy };
    const { invoke } = await launch(responses);
    expect(invoke).toHaveBeenCalledWith("runtime_invariants", {}, undefined);
    expect(screen.queryByText("Всё в порядке")).toBeNull();
    expect(screen.queryByText("Предупреждение")).toBeNull();
    responses.runtime_invariants = warning;
    await act(async () => vi.advanceTimersByTimeAsync(30000));
    expect(screen.queryByRole("button", { name: /Готово/ })).toBeNull();
    const trigger = button("Предупреждение");
    fireEvent.click(trigger);
    const panel = screen.getByRole("region", { name: "Состояние приложения" });
    expect(trigger).toHaveAttribute("aria-controls", panel.id);
    expect(panel).toHaveTextContent("Гарнитура отключена");
    expect(panel).toHaveTextContent("Выберите встроенный микрофон");
    expect(panel).not.toHaveTextContent("Модели загружены");
    fireEvent.keyDown(document, { key: "Escape" });
    expect(trigger).toHaveFocus();
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    responses.runtime_invariants = healthy;
    await act(async () => vi.advanceTimersByTimeAsync(30000));
    expect(screen.queryByText("Предупреждение")).toBeNull();
    expect(button(/Готово/)).toBeVisible();
  });
  it("заново проверяет при старте записи и выделяет ошибку среди предупреждений", async () => {
    const responses: Record<string, unknown> = {};
    await launch(responses);
    responses.runtime_invariants = {
      ...warning,
      issues: [
        ...warning.issues,
        {
          code: "disk",
          severity: "error",
          title: "Нет места на диске",
          detail: "Освободите место",
        },
      ],
    };
    click("Записать");
    const trigger = await screen.findByRole("button", { name: "Ошибка" });
    expect(trigger).toHaveAttribute("data-tone", "error");
    fireEvent.click(trigger);
    expect(screen.getByText("Нет места на диске")).toBeVisible();
    expect(screen.getByText("Микрофон недоступен")).toBeVisible();
    fireEvent.pointerDown(button("Пауза"));
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    expect(button("Стоп")).toBeEnabled();
  });
});

describe("Словарь", () => {
  it("объясняет синтаксис, блокирует повторное применение и обновляет реплики без распознавания", async () => {
    let finish!: (result: ReplayReport) => void;
    const pending = new Promise<ReplayReport>((resolve) => {
      finish = resolve;
    });
    const { api, library, invoke } = await launch({
      replay_library_vocabulary: pending,
    });
    const recover = vi.spyOn(api, "recover");
    const [meeting] = library.meetings;
    const updated = {
      ...meeting,
      segments: meeting.segments.map((s) => ({
        ...s,
        text: "Термин Deckhouse " + s.id,
      })),
    };
    vi.spyOn(api, "load").mockResolvedValue({
      ...library,
      meetings: [updated],
    });
    vocabulary();
    expect(screen.getByText("Deckhouse <= [декхаус*, дэкхаус*]")).toBeVisible();
    expect(screen.getByText(/Термин на латинице без вариантов/)).toBeVisible();
    click(allMeetings);
    const busy = button("Применяю словарь…");
    expect(busy).toBeDisabled();
    expect(busy).toHaveAttribute("aria-busy", "true");
    fireEvent.click(busy);
    await act(async () => finish(report));
    expect(invoke).toHaveBeenCalledWith(
      "replay_library_vocabulary",
      { folder: null },
      undefined,
    );
    expect(
      invoke.mock.calls.filter(([cmd]) => cmd === "replay_library_vocabulary"),
    ).toHaveLength(1);
    expect(button(allMeetings)).toBeEnabled();
    expect(screen.getByText(/Обновлено встреч: 1 из 6/)).toHaveTextContent(
      "Изменено реплик: 3 · Сохранено ручных правок: 2",
    );
    click("Встречи");
    openMeeting();
    click("Транскрипт");
    expect(screen.getByText("Термин Deckhouse s1")).toBeVisible();
    expect(recover).not.toHaveBeenCalled();
  });
  it("разрешает повторить после ошибки и не сообщает об успехе", async () => {
    const { api } = await launch({
      replay_library_vocabulary: new Error("Диск недоступен"),
    });
    const reload = vi.spyOn(api, "load");
    vocabulary();
    click(allMeetings);
    expect(
      await screen.findByText(/Не удалось применить словарь.*Диск недоступен/),
    ).toBeVisible();
    expect(button(allMeetings)).toBeEnabled();
    expect(screen.queryByText(/Обновлено встреч/)).toBeNull();
    expect(reload).toHaveBeenCalledOnce();
  });
  it("ждёт сохранения и не затирает правки, сделанные во время пересборки", async () => {
    let save!: () => void;
    let finish!: (result: ReplayReport) => void;
    const { api, invoke } = await launch({
      replay_meeting_vocabulary: new Promise<ReplayReport>((resolve) => {
        finish = resolve;
      }),
    });
    vi.spyOn(api, "save").mockReturnValueOnce(
      new Promise<void>((resolve) => {
        save = resolve;
      }),
    );
    openMeeting();
    const title = screen.getByLabelText("Название встречи");
    fireEvent.change(title, { target: { value: "Первое название" } });
    click("Ещё");
    click(singleMeeting);
    await screen.findByText("Применяю словарь…");
    expect(
      invoke.mock.calls.some(([cmd]) => cmd === "replay_meeting_vocabulary"),
    ).toBe(false);
    await act(async () => save());
    expect(invoke).toHaveBeenCalledWith(
      "replay_meeting_vocabulary",
      { id: "demo" },
      undefined,
    );
    fireEvent.change(title, { target: { value: "Новое название" } });
    await act(async () => finish(report));
    expect(title).toHaveValue("Новое название");
  });
  it.each(["встречи", "библиотеки"])(
    "отменяет пересборку %s при ошибке сохранения",
    async (scope) => {
      let fail!: (error: Error) => void;
      const { api, invoke } = await launch({});
      vi.spyOn(api, "save").mockReturnValueOnce(
        new Promise<void>((_, reject) => {
          fail = reject;
        }),
      );
      openMeeting();
      fireEvent.change(screen.getByLabelText("Название встречи"), {
        target: { value: "Изменение" },
      });
      if (scope === "встречи") {
        click("Ещё");
        click(singleMeeting);
      } else {
        vocabulary();
        click(allMeetings);
      }
      await act(async () => fail(new Error("Ошибка записи правок")));
      expect(await screen.findByText(/Ошибка записи правок/)).toBeVisible();
      expect(invoke.mock.calls.some(([cmd]) => cmd.startsWith("replay_"))).toBe(
        false,
      );
      expect(screen.queryByText("Применяю словарь…")).toBeNull();
    },
  );
  it("блокирует правку и повторную пересборку после перехода из настроек до обновления данных", async () => {
    let finish!: (value: ReplayReport) => void;
    const { api, library } = await launch({
      replay_library_vocabulary: new Promise<ReplayReport>((resolve) => {
        finish = resolve;
      }),
    });
    let refresh!: (value: typeof library) => void;
    vi.spyOn(api, "load").mockReturnValueOnce(
      new Promise((resolve) => {
        refresh = resolve;
      }),
    );
    vocabulary();
    click(allMeetings);
    click("Встречи");
    openMeeting();
    click("Транскрипт");
    const turn = screen.getByText(library.meetings[0].segments[0].text, {
      selector: ".turnText",
    });
    expect(turn).toBeDisabled();
    expect(button("Имена из Толка")).toBeDisabled();
    click("Ещё");
    expect(button("Применяю словарь…")).toBeDisabled();
    await act(async () => finish(report));
    expect(turn).toBeDisabled();
    await act(async () => refresh(library));
    expect(turn).toBeEnabled();
    expect(button(singleMeeting)).toBeEnabled();
  });
  it("не имитирует изменения и проверку в деморежиме", async () => {
    const { api } = await launch();
    const get = vi.spyOn(api, "getMeeting");
    openMeeting();
    click("Ещё");
    click(singleMeeting);
    expect(
      await screen.findByText(/В деморежиме словарь не меняет/),
    ).toBeVisible();
    expect(get).not.toHaveBeenCalled();
    expect(
      screen.queryByRole("button", { name: /Уточнить|Проверено/ }),
    ).toBeNull();
  });
});

describe("Проверка конспекта", () => {
  it("показывает счётчики без необязательных списков", async () => {
    await launch({
      summary_verification: {
        ...verification,
        ungrounded_tokens: undefined,
        respelled_terms: null,
        warnings: undefined,
      },
    });
    openMeeting();
    fireEvent.click(
      await screen.findByRole("button", { name: "Уточнить (2)" }),
    );
    expect(
      screen.getByRole("region", { name: "Проверка конспекта" }),
    ).toHaveTextContent("Подтверждено абзацев: 5 из 7");
  });
  it("раскрывает абзацы, неподтверждённые термины и исправления, закрывается по Escape", async () => {
    const { invoke } = await launch({ summary_verification: verification });
    openMeeting();
    fireEvent.click(
      await screen.findByRole("button", { name: "Уточнить (2)" }),
    );
    expect(invoke).toHaveBeenCalledWith(
      "summary_verification",
      { id: "demo" },
      undefined,
    );
    const details = screen.getByRole("region", { name: "Проверка конспекта" });
    expect(details).toHaveTextContent(
      "Подтверждено абзацев: 5 из 7 · Уточнить: 2",
    );
    expect(details).toHaveTextContent("Grafana, Loki");
    expect(details).toHaveTextContent("Deckhouze → Deckhouse");
    expect(details).toHaveTextContent("Сверьте название проекта");
    fireEvent.keyDown(document, { key: "Escape" });
    expect(details).not.toBeInTheDocument();
  });
  it("открывает обновлённый транскрипт и заново запрашивает проверку после применения к встрече", async () => {
    const responses: Record<string, unknown> = {
      summary_verification: {
        ...verification,
        flagged_paragraphs: 0,
        verified_paragraphs: 7,
        ungrounded_tokens: [],
        warnings: [],
      },
      replay_meeting_vocabulary: report,
    };
    const { api, library, invoke } = await launch(responses);
    const [meeting] = library.meetings;
    const get = vi.spyOn(api, "getMeeting").mockResolvedValue({
      ...meeting,
      segments: [{ ...meeting.segments[0], text: "Обсудили Deckhouse" }],
    });
    const recover = vi.spyOn(api, "recover");
    openMeeting();
    expect(
      await screen.findByRole("button", { name: "Проверено" }),
    ).toBeVisible();
    responses.summary_verification = null;
    click("Транскрипт");
    click("Ещё");
    click(singleMeeting);
    expect(
      await screen.findByText(/Словарь применён · Изменено реплик: 3/),
    ).toBeVisible();
    expect(invoke).toHaveBeenCalledWith(
      "replay_meeting_vocabulary",
      { id: "demo" },
      undefined,
    );
    expect(get).toHaveBeenCalledWith("demo");
    expect(recover).not.toHaveBeenCalled();
    expect(
      within(screen.getByLabelText("Транскрипт")).getByText(
        "Обсудили Deckhouse",
      ),
    ).toBeVisible();
    await waitFor(() =>
      expect(
        invoke.mock.calls.filter(([cmd]) => cmd === "summary_verification"),
      ).toHaveLength(2),
    );
    expect(screen.queryByText("Проверено")).toBeNull();
  });
});

describe("Расширение браузера", () => {
  const bridge = {
    installed: false,
    manifests: [],
    active_recordings: 0,
    pending_packets: 0,
    total_bytes: 0,
    host_name: "com.notetaker.browser_bridge",
    bundled_version: "0.48.1",
    extension_dir: "/home/user/.local/share/notetaker/chrome-extension",
    extension_extracted: false,
    extension_version: null as string | null,
    extension_up_to_date: false,
  };
  const connected = {
    ...bridge,
    installed: true,
    manifests: ["chrome.json", "edge.json"],
    active_recordings: 1,
    pending_packets: 17,
    total_bytes: 24576,
    extension_extracted: true,
    extension_version: "0.48.1",
    extension_up_to_date: true,
  };
  const extensionId = "abcdefghijklmnopabcdefghijklmnop";
  const connect = "Подключить расширение";
  function openBridge() {
    click("Настройки");
    click("Диктовка и импорт");
    return screen.getByLabelText("ID расширения");
  }

  it("показывает регистрацию, записи и пакеты из нативной очереди", async () => {
    const { invoke } = await launch({ browser_bridge_status: connected });
    openBridge();
    expect(await screen.findByText("Подключено")).toBeVisible();
    expect(invoke).toHaveBeenCalledWith("browser_bridge_status", {}, undefined);
    expect(screen.getByText("Манифестов · 2")).toBeVisible();
    expect(screen.getByText("Активных записей · 1")).toBeVisible();
    expect(screen.getByText("Пакетов в очереди · 17")).toBeVisible();
  });

  it("отклоняет короткий ID, заглавные буквы и символы вне диапазона a–p", async () => {
    const { invoke } = await launch({ browser_bridge_status: bridge });
    const input = openBridge();
    await screen.findByText("Не настроено");
    expect(screen.queryByText(/Пакетов в очереди/)).toBeNull();
    for (const value of ["abc", "A".repeat(32), "q".repeat(32)]) {
      fireEvent.change(input, { target: { value } });
      expect(input).toBeInvalid();
      expect(input).toHaveAccessibleDescription(
        /32 строчные латинские буквы от a до p/,
      );
      expect(button(connect)).toBeDisabled();
    }
    expect(
      invoke.mock.calls.some(([name]) => name === "install_browser_bridge"),
    ).toBe(false);
  });

  it("передаёт ID и выбранный браузер, затем запрашивает актуальные манифесты", async () => {
    const responses = {
      browser_bridge_status: { ...bridge, manifests: [] as string[] },
      install_browser_bridge: {
        installed: true,
        manifests: ["edge.json"],
        registry_updated: false,
      },
    };
    const { invoke } = await launch(responses);
    const input = openBridge();
    await screen.findByText("Не настроено");
    fireEvent.change(input, { target: { value: extensionId } });
    const browser = screen.getByLabelText("Браузер");
    expect(browser).toHaveValue("all");
    fireEvent.change(browser, { target: { value: "edge" } });
    responses.browser_bridge_status = connected;
    click(connect);
    expect(await screen.findByText("Подключено")).toBeVisible();
    expect(invoke).toHaveBeenCalledWith(
      "install_browser_bridge",
      { extensionId, browser: "edge" },
      undefined,
    );
    expect(screen.getByText("Манифестов · 2")).toBeVisible();
  });

  it("скачивает папку расширения и ZIP-архив по кнопкам в настройках", async () => {
    const responses = {
      browser_bridge_status: { ...bridge },
      extract_browser_extension: {
        path: "/home/user/.local/share/notetaker/chrome-extension",
        version: "0.48.1",
        files_written: 14,
        revealed: true,
      },
      open_browser_extension_dir: {
        path: "/home/user/.local/share/notetaker/chrome-extension",
      },
      save_browser_extension_zip: {
        path: "/home/user/Downloads/notetaker-chrome-extension-v0.48.1.zip",
        version: "0.48.1",
        files_packed: 14,
        bytes_written: 18432,
      },
    };
    const { invoke } = await launch(responses);
    openBridge();
    await screen.findByText("Не настроено");
    responses.browser_bridge_status = {
      ...bridge,
      extension_extracted: true,
      extension_version: "0.48.1",
      extension_up_to_date: true,
    };
    click("Скачать расширение (v0.48.1)");
    expect(await screen.findByText("Файлы готовы · v0.48.1")).toBeVisible();
    expect(invoke).toHaveBeenCalledWith(
      "extract_browser_extension",
      { reveal: true },
      undefined,
    );
    expect(
      screen.getByText("/home/user/.local/share/notetaker/chrome-extension"),
    ).toBeVisible();
    click("Открыть папку");
    expect(invoke).toHaveBeenCalledWith(
      "open_browser_extension_dir",
      {},
      undefined,
    );
    await screen.findByRole("button", { name: "Открыть папку" });
    click("Скачать ZIP");
    expect(
      await screen.findByText(
        "/home/user/Downloads/notetaker-chrome-extension-v0.48.1.zip",
      ),
    ).toBeVisible();
    expect(invoke).toHaveBeenCalledWith(
      "save_browser_extension_zip",
      {},
      undefined,
    );
  });

  it("не имитирует регистрацию в деморежиме", async () => {
    await launch();
    const input = openBridge();
    await screen.findByText("Подключение доступно в настольном приложении.");
    fireEvent.change(input, { target: { value: extensionId } });
    expect(button(connect)).toBeDisabled();
    expect(button("Скачать расширение")).toBeDisabled();
    expect(button("Скачать ZIP")).toBeDisabled();
    expect(screen.queryByText("Подключено")).toBeNull();
    expect(await browserBridgeStatus()).toBeNull();
    expect(await installBrowserBridge(extensionId, "all")).toBeNull();
    expect(await extractBrowserExtension(true)).toBeNull();
    expect(await saveBrowserExtensionZip()).toBeNull();
  });
});
