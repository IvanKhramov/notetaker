import { expect, it, vi } from "vitest";
import { bridge } from "./api/bridge";
import { preview, example } from "./api/preview";
import { day, search, tasksOf, writeTask } from "./model";
import { hunks } from "./components/Compare";
import css from "./style.css?raw";

it("экспортирует демовстречу в безопасный HTML и заметку Obsidian", async () => {
  const api = preview();
  const m = await api.getMeeting("demo");
  m.title = "<script>bad()</script>";
  const click = vi
    .spyOn(HTMLAnchorElement.prototype, "click")
    .mockImplementation(() => {});
  const html = await api.exportText("demo", "html");
  const note = await api.exportText("demo", "obsidian");
  expect(html.content).toContain("&lt;script&gt;");
  expect(html.content).not.toContain("<script>");
  expect(note.content).toMatch(/^---\ndate:/);
  expect(note.path).toMatch(/\.md$/);
  expect(click).toHaveBeenCalledTimes(2);
});

it("вызывает IPC в Tauri, не подменяет сбой демобиблиотекой", async () => {
  const invoke = vi.fn().mockRejectedValue(new Error("Нет доступа"));
  vi.stubGlobal("__TAURI_INTERNALS__", { invoke });
  try {
    const api = bridge();
    expect(api.demo).toBe(false);
    await expect(api.load()).rejects.toThrow("Нет доступа");
    expect(invoke.mock.calls[0][0]).toBe("list_meeting_entries");
    invoke.mockResolvedValue(undefined);
    await api.pause(true);
    await api.pause(false);
    expect(invoke.mock.calls.slice(1).map((c) => c[0])).toEqual([
      "pause_recording",
      "resume_recording",
    ]);
    invoke.mockResolvedValue(new ArrayBuffer(44));
    const wav = await api.meetingAudio("meeting-id", "mic");
    expect(invoke.mock.lastCall?.slice(0, 2)).toEqual([
      "meeting_audio",
      { id: "meeting-id", channel: "mic" },
    ]);
    expect(wav?.type).toBe("audio/wav");
    expect(wav?.size).toBe(44);
    invoke.mockResolvedValue({
      current_version: "0.42.0",
      available: {
        version: "0.43.0",
        tag: "v0.43.0",
        highlights: ["Новый релиз"],
        notes_url:
          "https://github.com/IvanKhramov/notetaker/releases/tag/v0.43.0",
        can_auto_install: true,
      },
    });
    const check = await api.checkUpdates?.();
    expect(check?.available?.version).toBe("0.43.0");
    expect(invoke.mock.lastCall?.[0]).toBe("check_updates");
    invoke.mockResolvedValue("Обновление подготовлено.");
    expect(await api.installUpdate?.()).toBe("Обновление подготовлено.");
    expect(invoke.mock.lastCall?.[0]).toBe("install_update");
    invoke.mockResolvedValue(undefined);
    await api.preferences({
      name: "Иван",
      provider: "По умолчанию",
      calendar: true,
      dark: true,
      onboarded: true,
    });
    expect(invoke.mock.lastCall?.slice(0, 2)).toEqual([
      "save_preferences",
      { name: "Иван", dark: true, onboarded: true },
    ]);

    const detailWithoutSummary = {
      meta: {
        id: "m-auto",
        title: "1-1",
        started_at: "2026-12-15T09:00:00Z",
        mode: "hybrid",
      },
      duration_secs: 60,
      notes: "",
      enhanced: "",
      bookmarks: [{ id: "b", timestamp_ms: 1234, label: "План" }],
      grouped_transcript: [
        {
          speaker_id: "me",
          speaker_name: "Иван",
          segments: [{ id: "s1", start_ms: 0, end_ms: 1456, text: "Привет" }],
        },
      ],
      participants: ["Иван"],
      attachments: [],
      audio_status: "available",
      audio_paths: {},
      sync_conflicts: [],
      merged_blocks: [],
    };
    const detailWithSummary = {
      ...detailWithoutSummary,
      enhanced: "## Итоги\n\nГотовый конспект",
    };
    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "recording_status") {
        return {
          phase: "idle",
          meeting_id: "m-auto",
          elapsed_ms: 60000,
          mic_level: 0,
          system_level: 0,
          milestones: ["ready"],
          channel_warnings: [],
        };
      }
      if (cmd === "get_meeting") return detailWithoutSummary;
      if (cmd === "auto_summarize") {
        return {
          generated: true,
          skipped: false,
          warnings: [],
          meeting: detailWithSummary,
        };
      }
      return undefined;
    });
    const detail = await api.getMeeting("m-auto");
    expect(detail.segments[0].endSeconds).toBe(1.456);
    expect(detail.bookmarks).toEqual([{ id: "b", at_ms: 1234, label: "План" }]);
    await api.meetingAnalytics("m-auto");
    await api.generateFollowup("m-auto", "messenger", false);
    expect(invoke.mock.calls.slice(-2).map((args) => args.slice(0, 2))).toEqual(
      [
        ["meeting_analytics", { id: "m-auto" }],
        [
          "generate_followup",
          { id: "m-auto", kind: "messenger", offline: false },
        ],
      ],
    );
    const stage3 = await api.processing?.();
    expect(stage3?.stage).toBe(3);
    expect(stage3?.segments?.length).toBe(1);
    await new Promise((r) => setTimeout(r, 0));
    const stage4 = await api.processing?.();
    expect(stage4?.stage).toBe(4);
    expect(stage4?.summary).toContain("Готовый конспект");
  } finally {
    vi.unstubAllGlobals();
  }
  expect(bridge().demo).toBe(true);
});
it("сохраняет документы и настройки демо в пределах их области", async () => {
  const api = preview(),
    initial = await api.load();
  const m = initial.meetings[0];
  await api.save({ ...m, notes: "Черновик" }, m);
  await api.preferences({ ...initial.preferences, dark: true });
  expect((await api.load()).meetings[0].notes).toBe("Черновик");
  expect((await preview().load()).preferences.dark).toBe(true);
  expect((await preview().load()).meetings[0].notes).toBe(m.notes);
});
it("пауза исключена из времени, тишина видна на отдельном канале", async () => {
  vi.useFakeTimers();
  const api = preview();
  await api.create(
    { mic: "Без сигнала", folder: "Команда", template: "Обычный", app: "Толк" },
    "Тест",
    undefined,
    "",
    true,
  );
  vi.advanceTimersByTime(3000);
  const status = await api.status();
  expect(status?.mic).toBe(0);
  expect(status?.system).toBeGreaterThan(0);
  await api.pause(true);
  vi.advanceTimersByTime(30000);
  expect((await api.status())?.elapsed).toBe(3);
  await api.pause(false);
  vi.advanceTimersByTime(2000);
  expect((await api.status())?.elapsed).toBe(5);
  expect((await api.stop()).duration).toBe(5);
  expect(await api.status()).toBeUndefined();
});
it("показывает источник и игнорирует пример задачи в коде", () => {
  const m = example();
  expect(search(m, "ПРИГЛАШЕНИЯ")?.source).toBe("Заметки");
  expect(search(m, "Метрика")?.source).toBe("Конспект");
  expect(search(m, "воронку")?.segment?.seconds).toBe(44);
  const original = "~~~\n- [ ] Пример\n~~~\n  - [ ] Вложенная";
  const task = tasksOf({ ...m, summary: original });
  expect(task).toHaveLength(1);
  const summary = writeTask(original, { ...task[0], done: true, due: day() });
  expect(tasksOf({ ...m, summary })[0]).toMatchObject({
    done: true,
    due: day(),
    owner: "",
  });
  expect(summary).toContain("  - [x]");
});
it("разделяет вставку, удаление и общий контекст", () => {
  expect(hunks("a\nb\nc", "a\nc\nd")).toEqual([
    { same: ["a"], ours: [], theirs: [] },
    { ours: ["b"], theirs: [] },
    { same: ["c"], ours: [], theirs: [] },
    { ours: [], theirs: ["d"] },
  ]);
});
it("обеспечивает контраст текста с поверхностями и основной кнопкой", () => {
  function luminance(hex: string) {
    const channels = hex
      .match(/../g)!
      .map((s) => Number.parseInt(s, 16) / 255)
      .map((c) => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
    return channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722;
  }
  const blocks = css.match(
    /\.app(?:\[data-theme=["']?dark["']?\])?\s*\{[^}]*--bg:[^}]+\}/g,
  )!;
  expect(blocks).toHaveLength(2);
  blocks.forEach((block, i) => {
    const values = Object.fromEntries(
      [...block.matchAll(/--(\w+):\s*#([a-f\d]+)/gi)].map(([, k, hex]) => [
        k,
        luminance(
          hex.length === 3
            ? hex
                .split("")
                .map((c) => c + c)
                .join("")
            : hex,
        ),
      ]),
    );
    function ratio(a: string, b: string) {
      return (
        (Math.max(values[a], values[b]) + 0.05) /
        (Math.min(values[a], values[b]) + 0.05)
      );
    }
    for (const bg of ["bg", "side", "paper", "hover"])
      for (const fg of ["ink", "muted", "red"])
        expect(ratio(bg, fg)).toBeGreaterThanOrEqual(4.5);
    expect(ratio("on", "green")).toBeGreaterThan(i ? 6 : 4.5);
  });
});
