import {
  act,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import type { Channel } from "@tauri-apps/api/core";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { preview } from "./api/preview";
import { resetAudioCheckForTests, type AudioSample } from "./api/audioCheck";

afterEach(() => {
  resetAudioCheckForTests();
  vi.unstubAllGlobals();
});

const click = (name: string | RegExp) =>
  fireEvent.click(screen.getByRole("button", { name }));

function native(admission?: Promise<void>) {
  let samples: Channel<AudioSample>;
  const invoke = vi.fn(
    async (command: string, args: { samples: Channel<AudioSample> }) => {
      if (command === "audio_check_status") return { running: false };
      if (command === "list_templates" || command === "list_templates_detailed")
        return [];
      if (command === "start_audio_check") {
        samples = args.samples;
        await admission;
      }
    },
  );
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke, transformCallback: () => 42 });
  function send(changes: Partial<AudioSample>) {
    act(() =>
      samples.onmessage({
        elapsed_ms: 100,
        duration_ms: 5000,
        mic_level: 0.25,
        system_level: 0.55,
        mic_peak: 0.5,
        system_peak: 0.8,
        mic_clipping: false,
        mic_silent: false,
        system_silent: false,
        running: true,
        summary: "",
        ...changes,
      }),
    );
  }
  return { invoke, send };
}

async function welcome() {
  const view = render(<App backend={preview()} />);
  await screen.findByText("Быстрый старт");
  return view;
}

describe("Проверка звука", () => {
  it("получает уровни каналов и показывает клиппинг и итог в быстром старте", async () => {
    await welcome();
    const { invoke, send } = native();
    click(/Проверить звук/);
    expect(invoke).toHaveBeenCalledWith(
      "start_audio_check",
      {
        durationSecs: 5,
        samples: expect.objectContaining({ id: 42 }),
      },
      undefined,
    );
    send({});
    expect(screen.getByLabelText("Микрофон")).toHaveValue(0.25);
    expect(screen.getByLabelText("Система")).toHaveValue(0.55);
    send({ elapsed_ms: 2000, mic_level: 0.8, mic_peak: 1, mic_clipping: true });
    expect(screen.getByLabelText("Микрофон")).toHaveValue(0.8);
    expect(screen.getByText(/Клиппинг/)).toHaveClass("badge-warning");
    expect(screen.getByText("Осталось 3 с")).toBeDisabled();
    send({
      elapsed_ms: 5000,
      running: false,
      mic_clipping: true,
      summary: "Сигнал микрофона перегружен (клиппинг)",
    });
    expect(screen.getByText(/Сигнал микрофона перегружен/)).toHaveClass(
      "badge-warning",
    );
    expect(screen.getByText(/Проверить звук/)).toBeEnabled();
    click("Начать");
    expect(invoke).not.toHaveBeenCalledWith(
      "stop_audio_check",
      expect.anything(),
      undefined,
    );
  });

  it("показывает тишину в настройках и отбрасывает показания после отмены", async () => {
    await welcome();
    click("Начать");
    click("Настройки");
    click("Запись и MCP");
    expect(screen.getByText("Проверить микрофон")).toBeVisible();
    const { invoke, send } = native();
    click(/Проверить звук/);
    send({
      mic_level: 0,
      system_level: 0,
      mic_silent: true,
      system_silent: true,
    });
    expect(screen.getByText("Микрофон не слышен")).toHaveClass("badge-warning");
    expect(screen.getByText("Система · нет сигнала")).toHaveClass(
      "badge-muted",
    );
    click("Остановить проверку");
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "stop_audio_check",
        { channelId: 42 },
        undefined,
      ),
    );
    send({ mic_clipping: true });
    expect(screen.queryByText(/Клиппинг/)).toBeNull();
    send({ running: false });
    expect(await screen.findByText("Проверка остановлена")).toBeVisible();
    expect(screen.getByLabelText("Микрофон")).toHaveValue(0);
  });

  it("не разрешает повторный запуск до завершения запуска и освобождения захвата", async () => {
    await welcome();
    let admit!: () => void;
    const started = new Promise<void>((resolve) => {
      admit = resolve;
    });
    const { invoke, send } = native(started);
    click(/Проверить звук/);
    click("Остановить проверку");
    const stopping = screen.getByRole("button", { name: "Останавливаю…" });
    expect(stopping).toBeDisabled();
    fireEvent.click(stopping);
    expect(invoke).toHaveBeenCalledTimes(1);
    await act(async () => admit());
    expect(invoke).toHaveBeenLastCalledWith(
      "stop_audio_check",
      { channelId: 42 },
      undefined,
    );
    send({ mic_clipping: true });
    expect(screen.queryByText(/Клиппинг/)).toBeNull();
    expect(stopping).toBeDisabled();
    fireEvent.click(stopping);
    expect(invoke).toHaveBeenCalledTimes(2);
    send({ running: false });
    expect(await screen.findByText(/Проверить звук/)).toBeEnabled();
    click(/Проверить звук/);
    expect(invoke).toHaveBeenCalledTimes(3);
    send({ running: false });
  });

  it.each([true, false])(
    "ждёт освобождения захвата при повторном открытии (явная остановка: %s)",
    async (explicitStop) => {
      await welcome();
      const { invoke, send } = native();
      click(/Проверить звук/);
      if (explicitStop) click("Остановить проверку");
      click("Начать");
      click("Настройки");
      await act(async () => {
        click("Запись и MCP");
      });
      expect(invoke.mock.calls.map(([command]) => command)).toContain(
        "audio_check_status",
      );
      const stopping = screen.getByRole("button", { name: "Останавливаю…" });
      expect(stopping).toBeDisabled();
      fireEvent.click(stopping);
      expect(
        invoke.mock.calls.filter(
          ([command]) => command === "start_audio_check",
        ),
      ).toHaveLength(1);
      expect(
        invoke.mock.calls.filter(([command]) => command === "stop_audio_check"),
      ).toHaveLength(1);
      send({ running: false });
      expect(await screen.findByText(/Проверить звук/)).toBeEnabled();
    },
  );

  it("при открытии ждёт завершения нативной проверки без локального канала", async () => {
    await welcome();
    click("Начать");
    click("Настройки");
    const { invoke } = native();
    invoke.mockResolvedValueOnce({ running: true });
    await act(async () => {
      click("Запись и MCP");
    });
    expect(screen.getByText("Останавливаю…")).toBeDisabled();
    expect(await screen.findByText(/Проверить звук/)).toBeEnabled();
    expect(
      invoke.mock.calls.filter(([command]) => command === "audio_check_status"),
    ).toHaveLength(2);
  });

  it("останавливает захват при закрытии до ответа на запуск", async () => {
    const view = await welcome();
    let admit!: () => void;
    const { invoke } = native(
      new Promise<void>((resolve) => {
        admit = resolve;
      }),
    );
    click(/Проверить звук/);
    view.unmount();
    admit();
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "stop_audio_check",
        { channelId: 42 },
        undefined,
      ),
    );
  });

  it("не подменяет отказ нативной проверки демонстрацией", async () => {
    await welcome();
    const { invoke } = native();
    invoke.mockRejectedValueOnce(
      "Сначала завершите запись, импорт или диктовку",
    );
    click(/Проверить звук/);
    expect(await screen.findByText(/Сначала завершите запись/)).toHaveRole(
      "alert",
    );
    expect(screen.queryByText(/Демонстрация индикаторов/)).toBeNull();
    expect(screen.getByText(/Проверить звук/)).toBeEnabled();
  });

  it("в браузере плавно меняет оба демонстрационных уровня пять секунд", async () => {
    await welcome();
    vi.useFakeTimers();
    click(/Проверить звук/);
    expect(screen.getByText(/Демонстрация индикаторов/)).toBeVisible();
    act(() => vi.advanceTimersByTime(100));
    const mic = screen.getByLabelText<HTMLMeterElement>("Микрофон");
    const system = screen.getByLabelText<HTMLMeterElement>("Система");
    const first = [mic.value, system.value];
    act(() => vi.advanceTimersByTime(100));
    expect(mic.value).not.toBe(first[0]);
    expect(system.value).not.toBe(first[1]);
    act(() => vi.advanceTimersByTime(4800));
    expect(screen.getByText("Репетиция завершена")).toBeVisible();
    expect(screen.queryByText(/Микрофон слышен/)).toBeNull();
    expect(mic.value).toBe(0);
  });
});
