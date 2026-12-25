import type { AnalysisRecord, Meeting, Preflight } from "../model";
import type { AudioChannel } from "./bridge";

export type Check = {
  label: string;
  ready: boolean;
  detail?: string;
  kind?: string;
  action_hint?: string;
};
export type Plan = {
  model: string;
  files: { name: string; bytes: number; installed: boolean }[];
  missing_bytes: number;
  total_bytes: number;
};
export type Progress = {
  source?: string;
  index?: number;
  message?: string;
  stage?: string;
  downloaded_bytes?: number;
  total_bytes?: number;
  percent?: number;
};
export type ImportResult = {
  source: string;
  meeting_id?: string;
  title?: string;
  error?: string;
};
export type Mode = {
  effective_mode: string;
  folder_mode?: string;
  warnings: string[];
  locked_by_policy: string[];
};
export type Call = {
  app: string;
  pid: number;
  is_browser?: boolean;
  auto_record?: boolean;
};
export type Template = {
  id: string;
  name: string;
  description: string;
  builtin: boolean;
};
export type QuickKind = "brief" | "protocol" | "tasks";
export type Disclosure = {
  target_label: string;
  total_meetings: number;
  local_included: number;
  local_skipped: number;
  total_files: number;
  total_bytes: number;
  categories: { key: string; label: string; files: number; bytes: number }[];
  sample_titles: string[];
};
export type Policy = {
  locked_fields: string[];
  force_local_mode: boolean;
  disable_cloud_sync: boolean;
  disable_auto_updates: boolean;
};
export type Hotkeys = {
  hotkey: string;
  recap_hotkey: string;
  bookmark_hotkey: string;
  error?: string;
  registered?: boolean;
};
export type Feed = { id: string; name: string };
export type Preset = { id: string; name: string; enabled?: boolean };
export type ModelOptions = { model?: string; diarize?: boolean };
export type Remote = {
  enabled: boolean;
  provider: string;
  base_url: string;
  model: string;
  language: string;
  folder_id?: string;
};
export interface Desktop {
  openSettings?: (uri: string) => Promise<void>;
  saveDictation(enabled: boolean, hotkey: string): Promise<void>;
  remote(): Promise<Remote>;
  saveRemote(config: Remote, apiKey?: string): Promise<void>;
  plan(options?: ModelOptions): Promise<Plan>;
  download(
    onProgress: (p: Progress) => void,
    options?: ModelOptions,
  ): Promise<void>;
  cancelDownload(): Promise<void>;
  importMedia(
    options: {
      sources: string[];
      folder?: string;
      mode?: string;
      autoSummary: boolean;
    },
    onProgress: (p: Progress) => void,
  ): Promise<ImportResult[]>;
  cancelImport(): Promise<void>;
  recover(id: string): Promise<Meeting>;
  getMeeting(id: string): Promise<Meeting>;
  preflight(options: Partial<Omit<Preflight, "mic">>): Promise<Mode>;
  saveCalls(detectCalls: boolean, autoRecordApps: string[]): Promise<void>;
  feeds(): Promise<Feed[]>;
  addFeed(name: string, url: string): Promise<void>;
  removeFeed(id: string): Promise<void>;
  testFeed(url: string): Promise<{ ok: boolean; error?: string } | void>;
  addTerm(term: string, alias?: string): Promise<void>;
  presets(): Promise<Preset[]>;
  saveVocabulary(presets: string[], enableItn: boolean): Promise<void>;
  clean(id: string): Promise<string>;
  exportText(
    id: string,
    format: string,
    destPath?: string,
  ): Promise<{ path: string; content: string }>;
  exportWav(
    id: string,
    channel?: AudioChannel,
    destPath?: string,
  ): Promise<{ path: string }>;
  renameSpeaker(
    id: string,
    speakerId: string,
    name: string,
  ): Promise<{ merged: boolean; merged_into?: string; undo_token?: string }>;
  undoMerge(id: string, undoToken: string): Promise<void>;
  templates(): Promise<Template[]>;
  quick(id: string, kind: QuickKind): Promise<AnalysisRecord>;
  disclosure(targetId: string): Promise<Disclosure>;
  hotkeys(): Promise<Hotkeys>;
  saveHotkeys(keys: Hotkeys): Promise<void>;
  indicator(show: boolean): Promise<void>;
  mute(muted: boolean): Promise<boolean>;
  discard(): Promise<string | null>;
  bookmark(): Promise<void>;
  mcp(
    client: string,
    scopeFolder?: string,
  ): Promise<{ snippet: string; skill_install: string }>;
  policy(): Promise<Policy>;
}
