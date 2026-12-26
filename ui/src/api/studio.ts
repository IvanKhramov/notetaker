import { invoke } from "@tauri-apps/api/core";
import type { Template } from "./desktop";

export type StudioTemplate = Template & { body: string };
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
  last_error?: string | null;
};
export type DictationEntry = { text: string; timestamp: string };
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
  last_error?: string | null;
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
let templates: StudioTemplate[] = [
  {
    id: "general",
    name: "Общий",
    builtin: true,
    description: "Основные итоги любой встречи",
    body: "## Кратко\nСформулируй главную мысль встречи.\n\n## Решения\nПеречисли договорённости.\n\n## Задачи\nУкажи ответственных и сроки, если они известны.",
  },
  {
    id: "standup",
    name: "Стендап",
    builtin: true,
    description: "Ежедневная встреча команды",
    body: "Для каждого участника выдели три пункта:\n\n- Что сделано\n- Планы на сегодня\n- Что мешает работе",
  },
  {
    id: "one-on-one",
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
};
let dictation: DictationStatus = {
  phase: "idle",
  enabled: false,
  hotkey: "",
  auto_paste: false,
  show_indicator: false,
  snippets: [{ trigger: "моя подпись", text: "С уважением, Иван" }],
};
let history: DictationEntry[] = [
  {
    text: "Давайте обсудим макеты завтра в десять.",
    timestamp: new Date().toISOString(),
  },
  {
    text: "Спасибо за встречу!",
    timestamp: new Date(Date.now() - 3600000).toISOString(),
  },
];

export const studio = {
  async templates() {
    return isPreview()
      ? templates
      : invoke<StudioTemplate[]>("list_templates_detailed");
  },
  async saveTemplate(item: StudioTemplate) {
    const { id, name, description, body } = item;
    if (!isPreview())
      return invoke("save_user_template", { id, name, description, body });
    templates = [...templates.filter((t) => t.id !== id), item];
  },
  async duplicateTemplate(sourceId: string, copy: StudioTemplate) {
    if (!isPreview())
      return invoke("duplicate_template", {
        sourceId,
        newId: copy.id,
        newName: copy.name,
      });
    templates = [...templates, copy];
  },
  async deleteTemplate(id: string) {
    if (!isPreview()) return invoke("delete_user_template", { id });
    templates = templates.filter((t) => t.id !== id);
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
    inbox = { ...inbox, processed_count: inbox.processed_count + 1 };
    return inbox;
  },
  async pickFolder() {
    return isPreview()
      ? "~/Записи встреч"
      : invoke<string | null>("pick_folder");
  },
  async dictation(): Promise<DictationStatus> {
    return isPreview() ? dictation : invoke("dictation_status");
  },
  async saveDictation(config: DictationConfig) {
    const { enabled, hotkey, snippets, auto_paste, show_indicator } = config;
    if (!isPreview())
      return invoke("save_dictation_config", {
        enabled,
        hotkey,
        snippets,
        autoPaste: auto_paste,
        showIndicator: show_indicator,
      });
    dictation = { ...dictation, ...config };
  },
  async history() {
    return isPreview()
      ? history
      : invoke<DictationEntry[]>("dictation_history");
  },
  async undo() {
    if (!isPreview()) return invoke("undo_last_dictation");
    history = history.slice(1);
  },
};
