import {
  day,
  briefItems,
  transcript,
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
import type { Bridge, FollowUpKind, MeetingInsights } from "./bridge";
import { studio } from "./studio";

export function previewInsights(m: Meeting): MeetingInsights {
  const text = m.segments.map((s) => s.text).join(" ");
  const starts = new Map<number, string>();
  if (m.segments.length) starts.set(0, "Начало");
  for (const mark of m.bookmarks ?? [])
    starts.set(mark.at_ms, mark.label || "Закладка");
  return {
    analytics: {
      total_turns: m.segments.length,
      total_words: text.match(/\S+/g)?.length ?? 0,
      question_count: text.match(/\?/g)?.length ?? 0,
    },
    chapters: [...starts]
      .sort(([a], [b]) => a - b)
      .map(([start_ms, title]) => ({ start_ms, title })),
  };
}

export function previewFollowup(
  m: Meeting,
  kind: FollowUpKind,
  offline: boolean,
) {
  const actions = briefItems(m).join("\n");
  if (offline || kind === "actions")
    return actions || "Нет решений и открытых задач.";
  const body = actions || m.summary || m.notes;
  if (!body.trim())
    throw new Error("Сначала добавьте заметки или создайте конспект");
  if (kind === "email")
    return "Тема: " + m.title + "\n\nКоллеги, спасибо за встречу!\n\n" + body;
  if (kind === "messenger")
    return m.title + "\n" + body.split("\n").slice(0, 5).join("\n");
  return "Краткий бриф · " + m.title + "\n\n" + body.slice(0, 600);
}

export function previewReport(m: Meeting, format: "html" | "obsidian") {
  const html = format === "html";
  const text = [m.summary, m.notes, transcript(m)].filter(Boolean).join("\n\n");
  const escape = (s: string) =>
    s.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
  const content = html
    ? '<!doctype html><meta charset="utf-8"><style>pre{white-space:pre-wrap}</style><h1>' +
      escape(m.title) +
      "</h1><pre>" +
      escape(text) +
      "</pre>"
    : "---\ndate: " +
      m.date +
      "\ntags: [meeting]\n---\n# " +
      m.title +
      "\n\n" +
      text;
  const path = "notetaker-demo." + (html ? "html" : "md");
  if (URL.createObjectURL) {
    const link = document.createElement("a");
    link.download = path;
    link.href = URL.createObjectURL(
      new Blob([content], { type: html ? "text/html" : "text/markdown" }),
    );
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  }
  return { path, content };
}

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
    bookmarks: [{ id: "beta", at_ms: 12000, label: "Запуск беты" }],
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
  const lookup = (id: string) => data.meetings.find((m) => m.id === id)!;
  const undo = new Map<string, Meeting["segments"]>();
  let remote: import("./desktop").Remote = {
    enabled: false,
    provider: "openai",
    base_url: "",
    model: "whisper-1",
    language: "ru",
  };
  let feeds: import("./desktop").Feed[] = [];
  let keys = { hotkey: "", recap_hotkey: "", bookmark_hotkey: "" };
  let installed = false,
    cancelled = false,
    importCancelled = false;
  const tick = () => new Promise((resolve) => setTimeout(resolve, 120));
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
      default_prompt: "Проведи аудит принятых решений, задач и скрытых рисков.",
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
    async saveDictation(dictationEnabled, dictationHotkey) {
      data.preferences = {
        ...data.preferences,
        dictationEnabled,
        dictationHotkey,
      };
    },
    async remote() {
      return remote;
    },
    async saveRemote(config) {
      remote = config;
    },
    async plan() {
      return {
        model: "Demo ASR",
        total_bytes: 100000000,
        missing_bytes: installed ? 0 : 100000000,
        files: [{ name: "ASR", bytes: 100000000, installed }],
      };
    },
    async download(update) {
      cancelled = false;
      for (let i = 1; i <= 10; i++) {
        await tick();
        if (cancelled) return;
        update({ percent: i * 10 });
      }
      installed = true;
    },
    async cancelDownload() {
      cancelled = true;
    },
    async importMedia({ sources, folder, mode, autoSummary }, update) {
      importCancelled = false;
      const results = [];
      for (const source of sources) {
        update({ source, stage: "Распознавание" });
        await tick();
        if (importCancelled) break;
        const m = {
          ...example(),
          id: crypto.randomUUID(),
          folder: folder ?? "",
          hybrid: mode === "hybrid",
          title: source.split(/[\\/]/).pop() || "Импорт",
          summary: autoSummary ? example().summary : "",
        };
        data = { ...data, meetings: [m, ...data.meetings] };
        results.push({ source, meeting_id: m.id, title: m.title });
      }
      return results;
    },
    async cancelImport() {
      importCancelled = true;
    },
    async recover(id) {
      const m = {
        ...lookup(id),
        unfinished: false,
        segments: lookup(id).segments.length
          ? lookup(id).segments
          : example().segments,
      };
      await this.save(m, lookup(id));
      return m;
    },
    async getMeeting(id) {
      return lookup(id);
    },
    async preflight() {
      return {
        effective_mode:
          data.preferences.provider === "Локальная модель" ? "local" : "hybrid",
        warnings: [],
        locked_by_policy: [],
      };
    },
    async saveCalls(detectCalls, autoRecordApps) {
      data.preferences = { ...data.preferences, detectCalls, autoRecordApps };
    },
    async feeds() {
      return feeds;
    },
    async addFeed(name) {
      feeds = [...feeds, { name, id: crypto.randomUUID() }];
    },
    async removeFeed(id) {
      feeds = feeds.filter((f) => f.id !== id);
    },
    async testFeed(url) {
      new URL(url);
    },
    async addTerm() {},
    async presets() {
      return ["IT", "Dev", "Product", "RU-VKS"].map((name) => ({
        id: name,
        name,
        enabled: data.preferences.vocabularyPresets?.includes(name),
      }));
    },
    async saveVocabulary(vocabularyPresets, enableItn) {
      data.preferences = { ...data.preferences, vocabularyPresets, enableItn };
    },
    async clean(id) {
      return lookup(id)
        .segments.map((s) =>
          s.text.replace(/(^|\s)(ну|ээ+|типа)[, ]+/giu, "$1"),
        )
        .join("\n");
    },
    async meetingAnalytics(id) {
      return previewInsights(lookup(id));
    },
    async generateFollowup(id, kind, offline) {
      return previewFollowup(lookup(id), kind, offline);
    },
    async exportText(id, format) {
      if (format === "html" || format === "obsidian")
        return previewReport(lookup(id), format);
      return {
        path: "Демо · " + id + "." + format,
        content: await this.clean(id),
      };
    },
    async exportWav(id) {
      return { path: "Демо · " + id + ".wav" };
    },
    async renameSpeaker(id, speakerId, name) {
      const m = lookup(id),
        merged = m.segments.some((s) => s.speaker === name),
        token = crypto.randomUUID();
      if (merged) undo.set(token, m.segments);
      await this.save(
        {
          ...m,
          segments: m.segments.map((s) =>
            (s.speakerId ?? s.speaker) === speakerId
              ? { ...s, speaker: name, speakerId: name }
              : s,
          ),
        },
        m,
      );
      return { merged, undo_token: merged ? token : undefined };
    },
    async undoMerge(id, token) {
      const m = lookup(id),
        before = undo.get(token);
      if (before)
        await this.save(
          {
            ...m,
            segments: m.segments.map((s, i) => ({
              ...s,
              speaker: before[i].speaker,
              speakerId: before[i].speakerId,
            })),
          },
          m,
        );
      undo.delete(token);
    },
    templates: studio.templates,
    async quick(id, kind) {
      const m = lookup(id);
      return {
        id: crypto.randomUUID(),
        title: kind,
        created_at: new Date().toISOString(),
        prompt: "",
        model: "demo",
        provider: "demo",
        mode: "local",
        meeting_ids: [id],
        included_sections: [],
        file_name: "",
        content:
          kind === "tasks"
            ? m.summary
                .split("\n")
                .filter((line) => line.includes("] "))
                .join("\n") || "Нет задач"
            : kind === "brief"
              ? m.summary.slice(0, 140)
              : m.summary || m.notes,
      };
    },
    async disclosure(targetId) {
      const t = targets.find((t) => t.target.id === targetId)!.target;
      const local = data.meetings.filter((m) => !m.hybrid).length;
      const rows = data.meetings.filter((m) => m.hybrid || t.include_local);
      const categories = Object.entries(t.selection)
        .filter(([key, v]) => key !== "all" && v)
        .map(([key]) => ({
          key,
          label: key,
          files: rows.length,
          bytes: rows.length * 1024,
        }));
      return {
        target_label: t.label,
        total_meetings: rows.length,
        local_included: t.include_local ? local : 0,
        local_skipped: t.include_local ? 0 : local,
        total_files: rows.length * categories.length,
        total_bytes: rows.length * categories.length * 1024,
        categories,
        sample_titles: rows.slice(0, 3).map((m) => m.title),
      };
    },
    async hotkeys() {
      return keys;
    },
    async saveHotkeys(next) {
      keys = next;
    },
    async indicator() {},
    async mute(muted) {
      if (recording) recording = { ...recording, mic_muted: muted };
      return muted;
    },
    async discard() {
      const id = recording?.id;
      recording = undefined;
      if (id) await this.trash(id);
      return id ?? null;
    },
    async bookmark() {},
    async mcp(client, scopeFolder) {
      return {
        snippet: JSON.stringify({
          client,
          command: "notetaker",
          args: [
            "mcp",
            ...(scopeFolder ? ["--scope-folder", scopeFolder] : []),
          ],
        }),
        skill_install: "notetaker skill install",
      };
    },
    async policy() {
      return {
        locked_fields: [],
        force_local_mode: false,
        disable_cloud_sync: false,
        disable_auto_updates: false,
      };
    },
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
      const { name, dark, onboarded, calendar, provider } = preferences;
      localStorage.setItem(
        key,
        JSON.stringify({ name, dark, onboarded, calendar, provider }),
      );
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
          recording.mic_muted ||
          config.mic === "Без сигнала" ||
          recording.paused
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
        meeting_ids: request.scope.kind === "meeting" ? [request.scope.id] : [],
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
          auto_upload: false,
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
      const selected = (await studio.templates()).find(
        (t) => t.id === template,
      );
      return (
        "## " +
        (selected?.name ?? template) +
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
