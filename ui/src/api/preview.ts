import {
  day,
  defaultExportSelection,
  tasksOf,
  decisions,
  type AnalysisPresetInfo,
  type AnalysisRecord,
  type ChatMessage,
  type CloudTargetStatus,
  type LlmScenarios,
  type Meeting,
  type Library,
  type Recording,
} from "../model";
import type { Bridge } from "./bridge";

const anna = "Анна Лебедева",
  pavel = "Павел Орлов",
  me = "Иван";
export function example(): Meeting {
  return {
    id: "demo",
    title: "Планирование спринта",
    date: day(),
    time: "10:00",
    duration: 1880,
    folder: "Команда",
    series: "Планирование",
    hybrid: false,
    people: [anna, pavel, me],
    notes:
      "## Запуск беты\n\nСначала дадим доступ дизайнерам. Сверить список участников с Анной.\n\n- [ ] Отправить приглашения",
    summary:
      "## Решения\n\nРешили открыть бету в пятницу для 20 участников. Метрика успеха: время до первой заметки.\n\n## Задачи\n\n- [ ] Подготовить макеты | Анна | " +
      day(-1) +
      "\n- [ ] Проверить аналитику | Иван | " +
      day(),
    attachments: ["Программа беты.pdf"],
    audioTracks: { system: true, mic: true },
    evidence: "s2",
    segments: [
      {
        id: "s1",
        seconds: 0,
        speaker: anna,
        text: "Давайте начнём с обновлённых макетов. Какой план на неделю?",
      },
      {
        id: "s2",
        seconds: 12,
        speaker: anna,
        text: "Предлагаю в пятницу открыть бету для 20 участников.",
      },
      {
        id: "s3",
        seconds: 27,
        speaker: me,
        text: "Согласен. Измерим время до первой заметки.",
      },
      {
        id: "s4",
        seconds: 44,
        speaker: "Спикер 3",
        text: "Проверю воронку регистрации и пришлю графики.",
      },
    ],
  };
}
export function seed(): Library {
  const base = example();
  const other = (
    id: string,
    title: string,
    offset: number,
    folder: string,
    notes: string,
    summary: string,
    extra: Partial<Meeting> = {},
  ): Meeting => ({
    id,
    title,
    date: day(offset),
    time: "14:30",
    duration: 1500 + Number(id) * 170,
    folder,
    notes,
    summary,
    segments: [{ id: "a", speaker: pavel, seconds: 0, text: notes }],
    people: [pavel, me],
    attachments: [],
    hybrid: false,
    ...extra,
  });
  const review = other(
    "2",
    "Ревью мобильного приложения",
    -1,
    "Дизайн",
    "Проверить сценарий первого входа.",
    "## Прототип\n\nРешили упростить первый экран.\n\n## Следующий шаг\n\n- [ ] Собрать отзывы | Павел | " +
      day(3),
    { hybrid: true, series: "Дизайн-ревью" },
  );
  review.conflict = review.summary
    .replace("упростить первый экран", "сохранить подсказку")
    .replace("Собрать отзывы", "Согласовать цвета");
  return {
    meetings: [
      base,
      other(
        "1",
        "Интервью с пользователем",
        0,
        "Исследования",
        "Важно быстро находить цитаты.",
        "Договорились повторить тест через месяц.",
        { stage: 1 },
      ),
      review,
      other(
        "3",
        "Встреча с Павлом",
        -1,
        "Команда",
        "Обсудить цели квартала.",
        "",
        { unfinished: true },
      ),
      other(
        "4",
        "Ретроспектива",
        -3,
        "Команда",
        "Собрали пожелания команды.",
        "Решили проводить короткие демо по средам.",
      ),
      other(
        "5",
        "Планирование запуска",
        -7,
        "Команда",
        "Проверить сроки.",
        "Решили перенести запуск на неделю.",
        { series: "Планирование" },
      ),
    ],
    folders: ["Команда", "Дизайн", "Исследования"],
    calendar: [
      {
        title: "Планирование спринта",
        time: "15:00",
        folder: "Команда",
        series: "Планирование",
      },
      {
        title: "Дизайн-ревью",
        time: "17:30",
        folder: "Дизайн",
        series: "Дизайн-ревью",
      },
    ],
    preferences: {
      name: me,
      calendar: true,
      retentionDays: 7,
      provider: "Локальная модель",
      dark: false,
      onboarded: false,
    },
    microphones: ["Встроенный микрофон", "USB-гарнитура", "Без сигнала"],
  };
}

export function preview(): Bridge {
  let data = seed();
  const key = "notetaker.preview.preferences";
  data.preferences = {
    ...data.preferences,
    ...JSON.parse(localStorage.getItem(key) ?? "{}"),
  };
  let recording: Recording | undefined;
  let config = { mic: "", app: "" };
  let lastTick = 0;
  const trash = new Map<string, Meeting>();
  const chats = new Map<string, ChatMessage[]>();
  const analyses = new Map<string, AnalysisRecord[]>();
  let scenarios: LlmScenarios = {
    summary: { provider: "", model: "" },
    chat: { provider: "", model: "" },
    analysis: { provider: "", model: "" },
  };
  let targets: CloudTargetStatus[] = [];
  const demoPresets: AnalysisPresetInfo[] = [
    {
      id: "questions_and_gaps",
      label: "Вопросы и пробелы",
      default_prompt:
        "Проанализируй все заданные вопросы, ответы из чата и материалы встреч.",
    },
    {
      id: "risks_and_decisions",
      label: "Решения, риски и противоречия",
      default_prompt:
        "Проведи аудит принятых решений, задач и скрытых рисков.",
    },
    {
      id: "cross_meeting_patterns",
      label: "Паттерны и динамика",
      default_prompt: "Найди повторяющиеся темы, блокеры и динамику прогресса.",
    },
    {
      id: "next_meeting_prep",
      label: "Подготовка к следующей встрече",
      default_prompt:
        "Подготовь повестку следующей встречи по задачам и вопросам.",
    },
    { id: "custom", label: "Свой запрос", default_prompt: "" },
  ];
  const scopeKeyOf = (scope?: { id?: string; folder?: string }) =>
    scope?.id ? "meeting:" + scope.id : "folder:" + (scope?.folder ?? "");
  return {
    demo: true,
    async load() {
      return data;
    },
    async save(m) {
      data = {
        ...data,
        meetings: data.meetings.map((old) => (old.id === m.id ? m : old)),
      };
    },
    async preferences(preferences) {
      localStorage.setItem(key, JSON.stringify(preferences));
      data = { ...data, preferences };
    },
    async folder(folder) {
      data = { ...data, folders: [...data.folders, folder] };
    },
    async trash(id) {
      const m = data.meetings.find((m) => m.id === id)!;
      trash.set(id, m);
      data = { ...data, meetings: data.meetings.filter((m) => m.id !== id) };
    },
    async deleteAudio(id) {
      data = {
        ...data,
        meetings: data.meetings.map((m) =>
          m.id === id
            ? {
                ...m,
                audio: undefined,
                audioTracks: { system: false, mic: false },
              }
            : m,
        ),
      };
    },
    async setRetentionDays(days) {
      data = {
        ...data,
        preferences: { ...data.preferences, retentionDays: days },
      };
      const audioStorage =
        days === null
          ? "Аудио хранится в папке встречи без ограничения срока."
          : days === 0
            ? "Аудио удаляется после успешной расшифровки."
            : `Аудио хранится в папке встречи ${days} дн.`;
      return [
        audioStorage,
        "Речь распознаётся на этом устройстве.",
        data.preferences.provider,
        "Отключена",
        "По запросу",
      ];
    },
    async restore(id) {
      const m = trash.get(id)!;
      data = { ...data, meetings: [m, ...data.meetings] };
      trash.delete(id);
    },
    async create(opts, title, series, notes, record) {
      if (record && recording) throw Error("Запись уже идёт");
      const m: Meeting = {
        id: crypto.randomUUID(),
        title,
        date: day(),
        time: new Date().toTimeString().slice(0, 5),
        duration: 0,
        folder: opts.folder,
        hybrid: data.preferences.provider !== "Локальная модель",
        notes,
        summary: "",
        segments: [],
        people: [data.preferences.name],
        attachments: [],
        series,
        unfinished: true,
      };
      data = { ...data, meetings: [m, ...data.meetings] };
      if (record) {
        config = opts;
        lastTick = Date.now();
        recording = { id: m.id, elapsed: 0, paused: false, mic: 0, system: 0 };
      }
      return m;
    },
    async pause(paused) {
      lastTick = Date.now();
      recording = { ...recording!, paused };
    },
    async status() {
      if (!recording) return;
      const now = Date.now();
      const elapsed =
        recording.elapsed + (recording.paused ? 0 : (now - lastTick) / 1000);
      lastTick = now;
      recording = {
        ...recording,
        elapsed,
        mic:
          config.mic === "Без сигнала" || recording.paused
            ? 0
            : 0.58 + Math.sin(now / 240) * 0.35,
        system:
          recording.paused || config.app === "Только микрофон"
            ? 0
            : 0.47 + Math.sin(now / 380) * 0.32,
      };
      return recording;
    },
    async stop() {
      const m = data.meetings.find((m) => m.id === recording!.id)!;
      const saved = {
        ...m,
        duration: Math.floor(recording!.elapsed),
        stage: 0,
        unfinished: false,
      };
      recording = undefined;
      await this.save(saved, m);
      return saved;
    },
    async ask(question, meetings, scope) {
      const items = meetings.flatMap((m) =>
        /задач/i.test(question)
          ? tasksOf(m)
              .filter((t) => !t.done)
              .map((t) => t.title)
          : decisions(m),
      );
      const answer =
        "**" +
        (/задач/i.test(question) ? "Открытые задачи" : "Итоги встреч") +
        "**\n\n" +
        (items.length
          ? items.map((i) => "- " + i).join("\n")
          : "По этому запросу пока нет данных.");
      const key = scopeKeyOf(scope);
      const list = chats.get(key) ?? [];
      list.push({
        id: crypto.randomUUID(),
        asked_at: new Date().toISOString(),
        question,
        answer,
        provider: data.preferences.provider,
      });
      chats.set(key, list);
      return answer;
    },
    async chatHistory(scope) {
      return [...(chats.get(scopeKeyOf(scope)) ?? [])];
    },
    async clearChatHistory(scope) {
      chats.delete(scopeKeyOf(scope));
    },
    async llmScenarios() {
      return structuredClone(scenarios);
    },
    async saveLlmScenarios(next) {
      scenarios = structuredClone(next);
    },
    async analysisPresets() {
      return demoPresets;
    },
    async listAnalyses(id) {
      return [...(analyses.get(id ?? "global") ?? [])];
    },
    async runAnalysis(request) {
      const targetKey =
        request.scope.kind === "meeting" ? request.scope.id : "global";
      const providerName =
        request.provider_override ||
        scenarios.analysis.provider ||
        data.preferences.provider;
      const sections = Object.entries(request.selection)
        .filter(([, v]) => Boolean(v))
        .map(([k]) => k);
      const record: AnalysisRecord = {
        id: crypto.randomUUID(),
        created_at: new Date().toISOString(),
        title: request.title || "Анализ другой нейронкой",
        prompt: request.prompt || "Сводный анализ",
        preset: request.preset,
        provider: providerName,
        model: request.model_override || scenarios.analysis.model || "",
        mode: "hybrid",
        meeting_ids:
          request.scope.kind === "meeting" ? [request.scope.id] : [],
        included_sections: sections,
        content:
          `## Анализ (${providerName})\n\n` +
          `Включены разделы: ${sections.join(", ")}.\n\n` +
          `Запрос: ${request.prompt || "Стандартный пресет"}`,
        file_name: `analysis-${Date.now()}.md`,
      };
      if (request.save) {
        const list = analyses.get(targetKey) ?? [];
        analyses.set(targetKey, [record, ...list]);
      }
      return record;
    },
    async cloudTargets() {
      return structuredClone(targets);
    },
    async cloudConnect(params) {
      const isYandex = params.provider === "yandex_disk";
      const id =
        params.targetId ??
        `${isYandex ? "yandex" : "gdrive"}-${targets.length + 1}`;
      const account = isYandex ? "user@yandex.ru" : "user@gmail.com";
      const status: CloudTargetStatus = {
        target: {
          id,
          provider: params.provider,
          label:
            params.label ||
            `${isYandex ? "Яндекс Диск" : "Google Drive"} (${account})`,
          account,
          remote_root:
            params.remoteRoot || (isYandex ? "/notetaker" : "notetaker"),
          enabled: true,
          auto_upload: true,
          include_local: false,
          debounce_secs: 45,
          folders: [],
          selection: defaultExportSelection(),
          oauth_client_id: params.clientId,
        },
        authorized: true,
        synced_files: 0,
        last_uploaded: 0,
        last_skipped_local: 0,
      };
      targets = [...targets.filter((t) => t.target.id !== id), status];
      return structuredClone(status);
    },
    async cloudSaveTarget(target) {
      const prev = targets.find((t) => t.target.id === target.id);
      const next: CloudTargetStatus = {
        target: structuredClone(target),
        authorized: prev?.authorized ?? true,
        last_sync_at: prev?.last_sync_at,
        last_error: prev?.last_error,
        synced_files: prev?.synced_files ?? 0,
        last_uploaded: prev?.last_uploaded ?? 0,
        last_skipped_local: prev?.last_skipped_local ?? 0,
      };
      targets = targets.map((t) => (t.target.id === target.id ? next : t));
      return structuredClone(next);
    },
    async cloudDisconnect(id) {
      targets = targets.filter((t) => t.target.id !== id);
    },
    async cloudSyncNow(params) {
      const selected = params?.targetId
        ? targets.filter((t) => t.target.id === params.targetId)
        : targets.filter((t) => t.target.enabled);
      const now = new Date().toISOString();
      return selected.map((item) => {
        const exported = data.meetings.filter(
          (m) => item.target.include_local || m.hybrid,
        );
        const skippedLocal = data.meetings.length - exported.length;
        const uploaded = Math.max(1, exported.length * 2);
        item.last_sync_at = now;
        item.last_uploaded = uploaded;
        item.synced_files = uploaded;
        item.last_skipped_local = skippedLocal;
        item.last_error = undefined;
        return {
          target_id: item.target.id,
          uploaded,
          skipped_unchanged: 0,
          skipped_local: skippedLocal,
          failed: 0,
          errors: [],
        };
      });
    },
    async names(m) {
      return m.segments.map((s) =>
        s.speaker.startsWith("Спикер") ? pavel : s.speaker,
      );
    },
    async generate(m, template) {
      return (
        "## " +
        template +
        "\n\n" +
        (decisions(m).join("\n") ||
          m.segments.map((s) => s.text).join(" ") ||
          m.notes) +
        "\n\n" +
        m.summary
          .split("\n")
          .filter((l) => l.includes("] "))
          .join("\n")
      );
    },
    async meetingAudio(_id, _channel) {
      // The preview player advances its own clock without a recording.
      return undefined;
    },
  };
}
