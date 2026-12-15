import type {
  Library,
  Meeting,
  Preferences,
  Preflight,
  Recording,
} from "../model";
import { preview } from "./preview";
import { nativeBridge } from "./native";

export type AudioChannel = "all" | "system" | "mic";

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

export interface Bridge {
  demo: boolean;
  live?: (id: string) => Promise<Meeting["segments"]>;
  rehearse?: (update: (levels: number[]) => void) => Promise<boolean[]>;
  cancelRehearsal?: () => Promise<void>;
  calendar?: () => Promise<Library["calendar"]>;
  diagnostics?: () => Promise<{
    privacy: string[];
    ready: [string, boolean][];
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
  names(meeting: Meeting): Promise<string[]>;
  generate(meeting: Meeting, template: string): Promise<string>;
  meetingAudio(id: string, channel?: AudioChannel): Promise<Blob | undefined>;
}
export function bridge(): Bridge {
  return "__TAURI_INTERNALS__" in window ? nativeBridge() : preview();
}
