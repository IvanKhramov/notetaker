import { invoke } from "@tauri-apps/api/core";
import type { Template } from "./desktop";

// Drafts may omit the path. Rust includes it even for built-in templates.
export type StudioTemplate = Template & { body: string; path?: string | null };
export type StudioTemplateDetail = StudioTemplate & { path: string | null };
export type Snippet = { trigger: string; text: string };
export type DictationConfig = {
  enabled: boolean;
  hotkey: string;
  snippets: Snippet[];
  auto_paste: boolean;
  show_indicator: boolean;
};
export type DictationStatus = DictationConfig & {
  phase: "idle" | "starting" | "listening" | "transcribing" | "cancelling";
  last_error: string | null;
  last_text: string | null;
  history_count: number;
};
export type DictationEntry = {
  text: string;
  timestamp: string;
  cancelled: boolean;
};
export type DictationUndo = {
  undone: DictationEntry;
  previous_text: string | null;
  history_count: number;
};
export type InboxConfig = {
  enabled: boolean;
  watch_dir: string | null;
  folder: string | null;
  mode: "local" | "hybrid";
  auto_summary: boolean;
  interval_secs: number;
};
export type InboxStatus = InboxConfig & {
  processed_count: number;
  quarantined_count: number;
  running: boolean;
  last_file: string | null;
  last_error: string | null;
  last_scan_at: string | null;
};

export const isPreview = () => !("__TAURI_INTERNALS__" in window);

export function studioError(error: unknown) {
  const message = String(error);
  return /command .*not found|unknown command/i.test(message)
    ? "Эта функция недоступна в текущей версии приложения."
    : message;
}

// Browser previews last for the current page only. A native error must never
// turn a real save, scan or undo into a successful demo operation.
let templates: StudioTemplateDetail[] = [
  {
    id: "general",
    path: null,
    name: "Общий",
    builtin: true,
    description: "Основные итоги любой встречи",
    body: "## Кратко\nСформулируй главную мысль встречи.\n\n## Решения\nПеречисли договорённости.\n\n## Задачи\nУкажи ответственных и сроки, если они известны.",
  },
  {
    id: "brief",
    path: null,
    name: "Кратко",
    builtin: true,
    description: "Короткий обзор",
    body: "Выдели основные договорённости и следующие шаги.",
  },
  {
    id: "standup",
    path: null,
    name: "Стендап",
    builtin: true,
    description: "Ежедневная встреча команды",
    body: "Для каждого участника выдели три пункта:\n\n- Что сделано\n- Планы на сегодня\n- Что мешает работе",
  },
  {
    id: "one-on-one",
    path: null,
    name: "Один на один",
    builtin: true,
    description: "Личная встреча и обратная связь",
    body: "Сохрани повестку. Раздели обратную связь и договорённости каждого участника.",
  },
];
let inbox: InboxStatus = {
  enabled: false,
  watch_dir: null,
  folder: null,
  mode: "local",
  auto_summary: false,
  interval_secs: 5,
  processed_count: 12,
  quarantined_count: 1,
  running: false,
  last_file: null,
  last_error: null,
  last_scan_at: null,
};
let dictation: DictationConfig = {
  enabled: false,
  hotkey: "",
  auto_paste: false,
  show_indicator: false,
  snippets: [{ trigger: "моя подпись", text: "С уважением, Иван" }],
};
let history: DictationEntry[] = [
  {
    text: "Давайте обсудим макеты завтра в десять.",
    cancelled: false,
    timestamp: new Date().toISOString(),
  },
  {
    text: "Спасибо за встречу!",
    cancelled: false,
    timestamp: new Date(Date.now() - 3600000).toISOString(),
  },
];

export const studio = {
  async templates() {
    return isPreview()
      ? templates
      : invoke<StudioTemplateDetail[]>("list_templates_detailed");
  },
  async saveTemplate(item: StudioTemplate) {
    const { id, name, description, body } = item;
    if (!isPreview())
      return invoke<StudioTemplateDetail>("save_user_template", {
        id,
        name,
        description,
        body,
      });
    const saved = { ...item, path: null };
    templates = [...templates.filter((t) => t.id !== id), saved];
    return saved;
  },
  async duplicateTemplate(sourceId: string, copy: StudioTemplate) {
    if (!isPreview())
      return invoke<StudioTemplateDetail>("duplicate_template", {
        sourceId,
        newId: copy.id,
        newName: copy.name,
      });
    const saved = { ...copy, path: null };
    templates = [...templates, saved];
    return saved;
  },
  async deleteTemplate(id: string) {
    if (!isPreview()) return invoke<null>("delete_user_template", { id });
    templates = templates.filter((t) => t.id !== id);
    return null;
  },
  async inbox() {
    return isPreview() ? inbox : invoke<InboxStatus>("watch_inbox_status");
  },
  async saveInbox(config: InboxConfig) {
    if (!isPreview())
      return invoke<InboxStatus>("save_watch_inbox", { config });
    inbox = { ...inbox, ...config };
    return inbox;
  },
  async scanInbox() {
    if (!isPreview()) return invoke<InboxStatus>("scan_watch_inbox_now");
    inbox = {
      ...inbox,
      processed_count: inbox.processed_count + 1,
      last_scan_at: new Date().toISOString(),
    };
    return inbox;
  },
  async pickFolder() {
    return isPreview()
      ? "~/Записи встреч"
      : invoke<string | null>("pick_folder");
  },
  async dictation(): Promise<DictationStatus> {
    if (!isPreview()) return invoke<DictationStatus>("dictation_status");
    return {
      ...dictation,
      phase: "idle",
      last_error: null,
      last_text: history[0]?.text ?? null,
      history_count: history.length,
    };
  },
  async saveDictation(config: DictationConfig) {
    const { enabled, hotkey, snippets, auto_paste, show_indicator } = config;
    if (!isPreview())
      return invoke<null>("save_dictation_config", {
        enabled,
        hotkey,
        snippets,
        autoPaste: auto_paste,
        showIndicator: show_indicator,
      });
    dictation = { ...dictation, ...config };
    return null;
  },
  async history() {
    return isPreview()
      ? history
      : invoke<DictationEntry[]>("dictation_history");
  },
  async undo(): Promise<DictationUndo> {
    if (!isPreview()) return invoke<DictationUndo>("undo_last_dictation");
    const undone = history[0];
    if (!undone) throw new Error("История диктовки пуста");
    history = history.slice(1);
    return {
      undone,
      previous_text: history[0]?.text ?? null,
      history_count: history.length,
    };
  },
};
