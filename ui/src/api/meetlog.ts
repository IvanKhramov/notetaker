import { invoke } from "@tauri-apps/api/core";
import type { Workspace } from "../context";
import type { Meeting } from "../model";
import { studioError } from "./studio";

export type RuntimeInvariants = {
  healthy: boolean;
  summary: string;
  issues: {
    code: string;
    severity: "info" | "warning" | "error";
    title: string;
    detail: string;
    action_hint?: string | null;
  }[];
};

export type SummaryVerification = {
  version: number;
  verified_at: string;
  pipeline: string;
  destination_fingerprint: string;
  total_paragraphs: number;
  verified_paragraphs: number;
  flagged_paragraphs: number;
  summary_hash?: string | null;
  ungrounded_tokens?: string[];
  respelled_terms?: {
    original: string;
    replacement: string;
    similarity: number;
  }[];
  warnings?: string[];
};

export type ReplayReport = {
  meetings_scanned: number;
  meetings_updated: number;
  segments_updated: number;
  edited_segments_preserved: number;
  reindexed: boolean;
};

export type BridgeBrowser = "all" | "chrome" | "edge" | "chromium";
export type BrowserBridgeStatus = {
  installed: boolean;
  manifests: string[];
  active_recordings: number;
  pending_packets: number;
  total_bytes: number;
  host_name: "com.notetaker.browser_bridge";
  bundled_version?: string;
  extension_dir?: string;
  extension_extracted?: boolean;
  extension_version?: string | null;
  extension_up_to_date?: boolean;
};

type BrowserBridgeInstall = {
  installed: true;
  manifests: string[];
  registry_updated: boolean;
};

export type BrowserExtensionExtract = {
  path: string;
  version: string;
  files_written: number;
  revealed: boolean;
};

export type BrowserExtensionZip = {
  path: string;
  version: string;
  files_packed: number;
  bytes_written: number;
};

// Native-only commands are unavailable in the browser preview.
async function command<T>(name: string, args: Record<string, unknown>) {
  if (!("__TAURI_INTERNALS__" in window)) return null;
  return invoke<T>(name, args);
}

export const runtimeInvariants = () =>
  command<RuntimeInvariants>("runtime_invariants", {});
export const browserBridgeStatus = () =>
  command<BrowserBridgeStatus>("browser_bridge_status", {});
export const installBrowserBridge = (
  extensionId: string,
  browser: BridgeBrowser,
) =>
  command<BrowserBridgeInstall>("install_browser_bridge", {
    extensionId,
    browser,
  });
export const extractBrowserExtension = (reveal = true) =>
  command<BrowserExtensionExtract>("extract_browser_extension", { reveal });
export const openBrowserExtensionDir = () =>
  command<{ path: string }>("open_browser_extension_dir", {});
export const saveBrowserExtensionZip = () =>
  command<BrowserExtensionZip>("save_browser_extension_zip", {});
export const summaryVerification = (id: string) =>
  command<SummaryVerification>("summary_verification", { id });
const replayMeetingVocabulary = (id: string) =>
  command<ReplayReport>("replay_meeting_vocabulary", { id });
const replayLibraryVocabulary = (folder: string | null = null) =>
  command<ReplayReport>("replay_library_vocabulary", { folder });

// Workspace.replace addresses meetings by ID only. Never copy a transcript
// between two folders that happen to contain the same meeting ID.
function uniqueMeetings(meetings: Meeting[]) {
  const byId = new Map<string, Meeting | null>();
  for (const m of meetings) byId.set(m.id, byId.has(m.id) ? null : m);
  return byId;
}

export async function applyVocabulary(
  { api, library, runReplay, replace, notify }: Workspace,
  meeting?: Meeting,
) {
  async function refresh() {
    if (meeting) {
      replace({ ...meeting, ...(await api.getMeeting(meeting.id)) }, meeting);
      return;
    }
    // The library report has counts only. Refresh in one pass, retaining
    // local state unrelated to transcript text.
    const updated = uniqueMeetings((await api.load()).meetings);
    const previous = uniqueMeetings(library.meetings);
    for (const [id, current] of updated) {
      const before = previous.get(id);
      if (!before || !current || (before.stage ?? 4) < 4) continue;
      const { segments } = current;
      if (
        segments.length !== before.segments.length ||
        segments.some((s, i) => s.text !== before.segments[i]?.text)
      )
        replace({ ...before, segments }, before);
    }
  }

  await runReplay(async () => {
    let report: ReplayReport | null;
    try {
      report = await (meeting
        ? replayMeetingVocabulary(meeting.id)
        : replayLibraryVocabulary());
    } catch (error) {
      // The engine may have committed some meetings before a later failure.
      const failure = "Не удалось применить словарь. " + studioError(error);
      try {
        await refresh();
      } catch (refreshError) {
        throw new Error(
          failure + " Не удалось обновить данные. " + String(refreshError),
        );
      }
      throw new Error(failure);
    }
    if (!report) {
      notify("В деморежиме словарь не меняет сохранённые встречи.");
      return;
    }
    if (meeting || report.meetings_updated) {
      try {
        await refresh();
      } catch (error) {
        throw new Error(
          "Словарь применён, но не удалось обновить данные. " + String(error),
        );
      }
    }

    const scope = meeting
      ? "Словарь применён"
      : `Обновлено встреч: ${report.meetings_updated} из ${report.meetings_scanned}`;
    notify(
      `${scope} · Изменено реплик: ${report.segments_updated} · Сохранено ручных правок: ${report.edited_segments_preserved}`,
    );
  });
}
