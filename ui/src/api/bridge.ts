import type { Desktop, Check } from "./desktop";
import type {
  AnalysisPresetInfo,
  AnalysisRecord,
  AnalysisRequest,
  ChatMessage,
  CloudProviderKind,
  CloudTargetConfig,
  CloudTargetStatus,
  Library,
  LlmScenarios,
  Meeting,
  Preferences,
  Preflight,
  Recording,
  SyncReport,
} from "../model";
import { preview } from "./preview";
import { nativeBridge } from "./native";

export type AudioChannel = "all" | "system" | "mic";
export type FollowUpKind = "email" | "messenger" | "actions" | "brief";
export type MeetingInsights = {
  analytics: {
    total_words: number;
    question_count: number;
    total_turns: number;
  };
  chapters: { title: string; start_ms: number }[];
};

export interface UpdateAvailable {
  version: string;
  tag: string;
  highlights: string[];
  notes_url: string;
  can_auto_install: boolean;
  download_url?: string;
}

export interface UpdateCheck {
  current_version: string;
  available?: UpdateAvailable;
}

export interface AppInfo {
  version: string;
  can_autostart: boolean;
  autostart: boolean;
  update_error?: string;
}

export interface CloudAuthCodeEvent {
  provider: CloudProviderKind;
  user_code: string;
  verification_url: string;
  expires_in: number;
}

export interface Bridge extends Desktop {
  onMeetingImported?: (receive: (id: string) => void) => Promise<() => void>;
  meetingAnalytics(id: string): Promise<MeetingInsights>;
  generateFollowup(
    id: string,
    kind: FollowUpKind,
    offline: boolean,
  ): Promise<string>;
  pickImportFiles?: () => Promise<string[]>;
  demo: boolean;
  live?: (id: string) => Promise<Meeting["segments"]>;
  rehearse?: (update: (levels: number[]) => void) => Promise<boolean[]>;
  cancelRehearsal?: () => Promise<void>;
  calendar?: () => Promise<Library["calendar"]>;
  diagnostics?: () => Promise<{
    privacy: string[];
    ready: Check[];
  }>;
  example?: () => Promise<Meeting>;
  processing?: () => Promise<Partial<Meeting>>;
  digest?: (start: string, end: string, folder: string) => Promise<string>;
  appInfo?: () => Promise<AppInfo>;
  setAutostart?: (enabled: boolean) => Promise<boolean>;
  openLogs?: () => Promise<void>;
  openUrl?: (url: string) => Promise<void>;
  checkUpdates?: () => Promise<UpdateCheck>;
  installUpdate?: () => Promise<string>;
  load(): Promise<Library>;
  save(meeting: Meeting, previous: Meeting): Promise<void>;
  preferences(settings: Preferences): Promise<void>;
  folder(name: string): Promise<void>;
  trash(id: string): Promise<void>;
  deleteAudio?: (id: string) => Promise<void>;
  setRetentionDays?: (days: number | null) => Promise<string[]>;
  restore(id: string): Promise<void>;
  create(
    options: Preflight,
    title: string,
    series: string | undefined,
    notes: string,
    record: boolean,
    url?: string,
    openCallLink?: boolean,
  ): Promise<Meeting>;
  pause(paused: boolean): Promise<void>;
  status(): Promise<Recording | undefined>;
  stop(): Promise<Meeting>;
  ask(
    question: string,
    meetings: Meeting[],
    scope?: { id?: string; folder?: string },
  ): Promise<string>;
  chatHistory?: (scope?: {
    id?: string;
    folder?: string;
  }) => Promise<ChatMessage[]>;
  clearChatHistory?: (scope?: {
    id?: string;
    folder?: string;
  }) => Promise<void>;
  llmScenarios?: () => Promise<LlmScenarios>;
  saveLlmScenarios?: (scenarios: LlmScenarios) => Promise<void>;
  analysisPresets?: () => Promise<AnalysisPresetInfo[]>;
  listAnalyses?: (id?: string) => Promise<AnalysisRecord[]>;
  runAnalysis?: (request: AnalysisRequest) => Promise<AnalysisRecord>;
  cloudTargets?: () => Promise<CloudTargetStatus[]>;
  cloudConnect?: (params: {
    provider: CloudProviderKind;
    label?: string;
    remoteRoot?: string;
    clientId?: string;
    clientSecret?: string;
    targetId?: string;
    onCode?: (event: CloudAuthCodeEvent) => void;
  }) => Promise<CloudTargetStatus>;
  cloudCancelConnect?: () => Promise<void>;
  cloudSaveTarget?: (target: CloudTargetConfig) => Promise<CloudTargetStatus>;
  cloudDisconnect?: (id: string) => Promise<void>;
  cloudSyncNow?: (params?: {
    targetId?: string;
    meetingId?: string;
  }) => Promise<SyncReport[]>;
  names(meeting: Meeting): Promise<string[]>;
  generate(meeting: Meeting, template: string): Promise<string>;
  meetingAudio(id: string, channel?: AudioChannel): Promise<Blob | undefined>;
}
export function bridge(): Bridge {
  return "__TAURI_INTERNALS__" in window ? nativeBridge() : preview();
}
