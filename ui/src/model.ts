export type Page =
  | "Встречи"
  | "Чат"
  | "Задачи"
  | "Люди"
  | "Серии"
  | "Дайджест"
  | "Настройки"
  | "Поиск"
  | "Встреча";
export type Segment = {
  id: string;
  seconds: number;
  endSeconds?: number;
  speakerId?: string;
  speaker: string;
  text: string;
};
export type Meeting = {
  id: string;
  title: string;
  date: string;
  time: string;
  duration: number;
  folder: string;
  hybrid: boolean;
  series?: string;
  seriesId?: string;
  people: string[];
  notes: string;
  summary: string;
  segments: Segment[];
  bookmarks?: { id: string; at_ms: number; label?: string }[];
  attachments: string[];
  audio?: string;
  audioTracks?: { system: boolean; mic: boolean };
  conflict?: string;
  conflictField?: "summary" | "notes";
  stage?: number;
  eta?: number;
  unfinished?: boolean;
  evidence?: string;
};
export type Appointment = {
  title: string;
  time: string;
  folder: string;
  series: string;
  endMs?: number;
  url?: string;
};
export type Preferences = {
  detectCalls?: boolean;
  autoRecordApps?: string[];
  vocabularyPresets?: string[];
  enableItn?: boolean;
  dictationEnabled?: boolean;
  dictationHotkey?: string;
  name: string;
  provider: string;
  calendar: boolean;
  calendarIgnored?: string[];
  retentionDays?: number | null;
  dark: boolean;
  onboarded: boolean;
};

export function normalizeIgnoredPatterns(patterns: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const raw of patterns) {
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const key = trimmed.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      out.push(trimmed);
    }
  }
  return out;
}

export function isIgnoredEvent(title: string, patterns?: string[]): boolean {
  if (!patterns?.length) return false;
  const hay = title.toLowerCase();
  return patterns.some((raw) => {
    const needle = raw.trim().toLowerCase();
    return needle.length > 0 && hay.includes(needle);
  });
}
export type Library = {
  providers?: string[];
  sources?: string[];
  hybrid?: boolean;
  privacy?: string[];
  ready?: import("./api/desktop").Check[];
  meetings: Meeting[];
  folders: string[];
  calendar: Appointment[];
  preferences: Preferences;
  microphones: string[];
};
export type Preflight = {
  mic: string;
  app: string;
  folder: string;
  template: string;
};
export type Recording = {
  id: string;
  elapsed: number;
  warning?: string;
  finalizing?: boolean;
  mic_muted?: boolean;
  paused: boolean;
  mic: number;
  system: number;
};
export type ChatMessage = {
  id?: string;
  asked_at?: string;
  question: string;
  answer: string;
  provider?: string;
  model?: string;
};
export type ExportSelection = {
  all: boolean;
  summary: boolean;
  transcript: boolean;
  notes: boolean;
  chat: boolean;
  tasks: boolean;
  bookmarks: boolean;
  analyses: boolean;
  attachments: boolean;
  audio: boolean;
  ai_bundle: boolean;
};
export function defaultExportSelection(): ExportSelection {
  return {
    all: false,
    summary: true,
    transcript: true,
    notes: true,
    chat: true,
    tasks: true,
    bookmarks: true,
    analyses: true,
    attachments: true,
    audio: false,
    ai_bundle: true,
  };
}
export function everythingExportSelection(): ExportSelection {
  return {
    all: true,
    summary: true,
    transcript: true,
    notes: true,
    chat: true,
    tasks: true,
    bookmarks: true,
    analyses: true,
    attachments: true,
    audio: true,
    ai_bundle: true,
  };
}
export type CloudProviderKind = "yandex_disk" | "google_drive";
export type CloudTargetConfig = {
  id: string;
  provider: CloudProviderKind;
  label: string;
  account?: string;
  remote_root: string;
  enabled: boolean;
  auto_upload: boolean;
  include_local: boolean;
  debounce_secs: number;
  folders: string[];
  selection: ExportSelection;
  oauth_client_id?: string;
};
export type CloudTargetStatus = {
  target: CloudTargetConfig;
  authorized: boolean;
  last_sync_at?: string;
  last_error?: string;
  synced_files: number;
  last_uploaded: number;
  last_skipped_local: number;
};
export type SyncReport = {
  target_id: string;
  uploaded: number;
  skipped_unchanged: number;
  skipped_local: number;
  failed: number;
  errors: string[];
};
export type ModelChoice = {
  provider: string;
  model: string;
};
export type LlmScenarios = {
  summary: ModelChoice;
  chat: ModelChoice;
  analysis: ModelChoice;
};
export type AnalysisPreset =
  | "questions_and_gaps"
  | "risks_and_decisions"
  | "cross_meeting_patterns"
  | "next_meeting_prep"
  | "custom";
export type AnalysisPresetInfo = {
  id: AnalysisPreset;
  label: string;
  default_prompt: string;
};
export type AnalysisScope =
  | { kind: "meeting"; id: string }
  | { kind: "meetings"; ids: string[] }
  | { kind: "folder"; name: string }
  | { kind: "all" };
export type AnalysisRequest = {
  scope: AnalysisScope;
  selection: ExportSelection;
  preset?: AnalysisPreset;
  prompt: string;
  title?: string;
  provider_override?: string;
  model_override?: string;
  save: boolean;
};
export type AnalysisRecord = {
  id: string;
  created_at: string;
  title: string;
  prompt: string;
  preset?: string;
  provider: string;
  model: string;
  mode: "local" | "hybrid";
  meeting_ids: string[];
  included_sections: string[];
  content: string;
  file_name: string;
};
export type Task = {
  meeting: string;
  line: number;
  title: string;
  owner: string;
  due: string;
  done: boolean;
};
export const steps = [
  "Аудио сохранено",
  "Распознавание",
  "Спикеры",
  "Конспект",
  "Готово",
];
export const providers = ["Локальная модель", "OpenAI", "Совместимый API"];
export function day(offset = 0, date = new Date()) {
  const d = new Date(date);
  d.setDate(d.getDate() + offset);
  return [
    d.getFullYear(),
    String(d.getMonth() + 1).padStart(2, "0"),
    String(d.getDate()).padStart(2, "0"),
  ].join("-");
}
export function prettyDate(date: string) {
  return date === day()
    ? "Сегодня"
    : date === day(-1)
      ? "Вчера"
      : new Date(date + "T12:00").toLocaleDateString("ru", {
          day: "numeric",
          month: "long",
          year: date.startsWith(day().slice(0, 4)) ? undefined : "numeric",
        });
}
export const clock = (seconds: number) =>
  [Math.floor(seconds / 60), Math.floor(seconds % 60)]
    .map((n) => String(n).padStart(2, "0"))
    .join(":");
export function tasksOf(m: Meeting): Task[] {
  const tasks: Task[] = [];
  let fenced = false;
  m.summary.split("\n").forEach((row, line) => {
    if (/^\s*(```|~~~)/.test(row)) fenced = !fenced;
    const match = row.match(/^\s*(?:[-+*]|\d+\.)\s+\[([ xX])\]\s+(.*)$/);
    if (!match || fenced) return;
    const [title, owner = "", due = ""] = match[2].split(/\s*\|\s*|\s+-\s+/);
    tasks.push({
      meeting: m.id,
      line,
      title,
      owner,
      due,
      done: match[1] !== " ",
    });
  });
  return tasks;
}
export function writeTask(text: string, t: Task) {
  const lines = text.split("\n");
  const prefix = lines[t.line]?.match(/^\s*(?:[-+*]|\d+\.)\s+/)?.[0] ?? "- ";
  const row =
    prefix +
    "[" +
    (t.done ? "x" : " ") +
    "] " +
    t.title +
    " | " +
    t.owner +
    " | " +
    t.due;
  if (t.line === -1) return text.trimEnd() + "\n\n" + row;
  lines[t.line] = row;
  return lines.join("\n");
}
export const decisions = (m: Meeting) =>
  m.summary.split("\n").filter((s) => /решили|решение:|договорились/iu.test(s));
export function transcript(m: Meeting) {
  return m.segments
    .map((s) => clock(s.seconds) + " " + s.speaker + ": " + s.text)
    .join("\n");
}
export const briefItems = (m: Meeting) => [
  ...decisions(m),
  ...tasksOf(m)
    .filter((t) => !t.done)
    .map((t) => "- [ ] " + t.title + (t.owner ? " · " + t.owner : "")),
];
export const scopes = ["Заметки", "Конспект", "Транскрипт"] as const;
export function search(m: Meeting, q: string) {
  const query = q.toLocaleLowerCase().trim();
  const sources = [
    { text: m.notes, source: scopes[0] },
    { text: m.summary, source: scopes[1] },
    ...m.segments.map((s) => ({ text: s.text, source: scopes[2], segment: s })),
    { text: m.title, source: scopes[0] },
  ];
  for (const source of sources) {
    const i = source.text.toLocaleLowerCase().indexOf(query);
    if (i >= 0)
      return {
        ...source,
        segment: "segment" in source ? source.segment : undefined,
        before: source.text.slice(Math.max(0, i - 34), i),
        match: source.text.slice(i, i + query.length),
        after: source.text.slice(i + query.length, i + query.length + 92),
      };
  }
}
