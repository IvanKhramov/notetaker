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
  ungrounded_tokens: string[];
  respelled_terms: {
    original: string;
    replacement: string;
    similarity: number;
  }[];
  warnings: string[];
};

export type ReplayReport = {
  meetings_scanned: number;
  meetings_updated: number;
  segments_updated: number;
  edited_segments_preserved: number;
  reindexed: boolean;
};

// Preview has neither on-disk verification reports nor a replay engine.
async function command<T>(name: string, args: Record<string, unknown>) {
  if (!("__TAURI_INTERNALS__" in window)) return null;
  return invoke<T>(name, args);
}

export const runtimeInvariants = () =>
  command<RuntimeInvariants>("runtime_invariants", {});
export const summaryVerification = (id: string) =>
  command<SummaryVerification>("summary_verification", { id });
export const replayMeetingVocabulary = (id: string) =>
  command<ReplayReport>("replay_meeting_vocabulary", { id });
export const replayLibraryVocabulary = (folder: string | null = null) =>
  command<ReplayReport>("replay_library_vocabulary", { folder });

// Workspace.replace addresses meetings by ID only. Never copy a transcript
// between two folders that happen to contain the same meeting ID.
function uniqueMeetings(meetings: Meeting[]) {
  const byId = new Map<string, Meeting | null>();
  for (const m of meetings) byId.set(m.id, byId.has(m.id) ? null : m);
  return byId;
}

export async function applyVocabulary(
  { api, library, enqueue, waitForSaves, replace, notify }: Workspace,
  meeting?: Meeting,
) {
  await waitForSaves();
  await enqueue(async () => {
    const report = await (
      meeting ? replayMeetingVocabulary(meeting.id) : replayLibraryVocabulary()
    ).catch((error) => {
      throw new Error("Не удалось применить словарь. " + studioError(error));
    });
    if (!report) {
      notify("В деморежиме словарь не меняет сохранённые встречи.");
      return;
    }

    try {
      if (meeting) {
        replace({ ...meeting, ...(await api.getMeeting(meeting.id)) }, meeting);
      } else if (report.meetings_updated) {
        // The library report has counts only. Refresh in one pass, retaining
        // in-flight edits and local state unrelated to transcript text.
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
    } catch (error) {
      throw new Error(
        "Словарь применён, но не удалось обновить данные. " + String(error),
      );
    }

    const scope = meeting
      ? "Словарь применён"
      : `Обновлено встреч: ${report.meetings_updated} из ${report.meetings_scanned}`;
    notify(
      `${scope} · Изменено реплик: ${report.segments_updated} · Сохранено ручных правок: ${report.edited_segments_preserved}`,
    );
  });
}
