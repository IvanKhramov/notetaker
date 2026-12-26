import { invoke } from "@tauri-apps/api/core";
import type { Meeting } from "../model";

type Details = {
  title: string;
  started_at: string;
  folder: string | null;
};

export type RelatedMeeting = Details & {
  id: string;
  reasons: string[];
  score: number;
};

export type TopicMention = Details & {
  meeting_id: string;
  match_count: number;
  excerpt: string;
};

// Coalesce edits, let queued saves reach disk and ignore obsolete IPC replies.
export function scheduleRelationRead<T>(
  saved: () => Promise<void>,
  read: () => Promise<T>,
  apply: (rows: T) => void,
  fail: (error: unknown) => void,
) {
  let active = true;
  const timer = window.setTimeout(async () => {
    try {
      await saved();
      if (!active) return;
      const rows = await read();
      if (active) apply(rows);
    } catch (error) {
      if (active) fail(error);
    }
  }, 250);
  return () => {
    active = false;
    window.clearTimeout(timer);
  };
}

function details(m: Meeting): Details {
  return {
    title: m.title,
    started_at: m.date + "T" + m.time,
    folder: m.folder || null,
  };
}

function participants(m: Meeting) {
  return new Map(
    m.people
      .map((name) => [name.trim().toLowerCase(), name.trim()] as const)
      .filter(
        ([key]) =>
          key &&
          !/^(я|спикер|участник|гость|speaker|unknown|me)[\s\d_-]*$/u.test(key),
      ),
  );
}

// Preview has no on-disk index. Use overlap of meaningful words as a
// lightweight approximation of the service's weighted topic similarity.
function topics(m: Meeting) {
  return new Set(
    [m.title, m.summary, m.notes]
      .join(" ")
      .toLowerCase()
      .replaceAll("ё", "е")
      .split(/[^\p{L}\p{N}]+/u)
      .filter(
        (word) =>
          word.length >= 3 &&
          /\p{L}/u.test(word) &&
          !/^(для|как|что|или|это|все|при|про|встреча|итоги|решения|задачи|the|and|for|with|meeting)$/.test(
            word,
          ),
      ),
  );
}

export async function relatedMeetings(
  meetings: Meeting[],
  id: string,
  limit = 4,
): Promise<RelatedMeeting[]> {
  limit = Math.min(12, Math.max(1, limit));
  if ("__TAURI_INTERNALS__" in window)
    return invoke("related_meetings", { id, limit });

  const source = meetings.find((m) => m.id === id);
  if (!source) return [];
  const people = participants(source);
  const words = topics(source);
  const series = source.seriesId || source.series;
  const rows: RelatedMeeting[] = [];
  for (const m of meetings) {
    if (m.id === id) continue;
    const reasons = [];
    let score = 0;
    const other = participants(m);
    const shared = [...people.keys()].filter((name) => other.has(name));
    const sameSeries = series
      ? series === (m.seriesId || m.series)
      : !m.seriesId &&
        !m.series &&
        source.title.trim() &&
        source.title.trim().toLowerCase() === m.title.trim().toLowerCase() &&
        shared.length &&
        shared.length === people.size &&
        shared.length === other.size;
    if (sameSeries) {
      score += 0.4;
      reasons.push("Та же серия");
    }
    if (shared.length) {
      score +=
        (0.25 * shared.length) / (people.size + other.size - shared.length);
      reasons.push(
        "Общие участники: " +
          shared
            .slice(0, 3)
            .map((key) => people.get(key))
            .join(", "),
      );
    }
    if (source.folder && source.folder === m.folder) {
      score += 0.1;
      reasons.push("Та же папка");
    }
    const terms = topics(m);
    const common = [...terms].filter((term) => words.has(term));
    if (common.length) {
      score += (0.25 * common.length) / Math.sqrt(words.size * terms.size);
      reasons.push("Общие темы: " + common.slice(0, 3).join(", "));
    }
    if (reasons.length) rows.push({ ...details(m), id: m.id, score, reasons });
  }
  return rows
    .sort(
      (a, b) =>
        b.score - a.score ||
        b.started_at.localeCompare(a.started_at) ||
        a.id.localeCompare(b.id),
    )
    .slice(0, limit);
}

export function topicPattern(query: string) {
  return new RegExp(query.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"), "giu");
}

export function inTopicFolder(folder: string, selected: string | null) {
  return (
    selected === null ||
    folder === selected ||
    (!!selected && folder.startsWith(selected + "/"))
  );
}

export async function topicTimeline(
  meetings: Meeting[],
  query: string,
  folder: string | null,
  limit = 20,
): Promise<TopicMention[]> {
  query = query.trim();
  if (!query) return [];
  limit = Math.min(50, Math.max(1, limit));
  if ("__TAURI_INTERNALS__" in window)
    return invoke("topic_timeline", { query, folder, limit });

  const pattern = topicPattern(query);
  const rows: TopicMention[] = [];
  for (const m of meetings) {
    if (!inTopicFolder(m.folder, folder)) continue;
    let count = 0;
    let excerpt = "";
    for (const text of [
      m.summary,
      m.notes,
      ...m.segments.map((s) => s.text),
      m.title,
    ]) {
      for (const match of text.matchAll(pattern)) {
        count++;
        if (excerpt) continue;
        const points = Array.from(text);
        const at = Array.from(text.slice(0, match.index)).length;
        const start = Math.max(0, at - 64);
        const end = start + 192;
        excerpt =
          (start ? "…" : "") +
          points.slice(start, end).join("").trim().replace(/\s+/g, " ") +
          (end < points.length ? "…" : "");
      }
    }
    if (count)
      rows.push({
        ...details(m),
        meeting_id: m.id,
        match_count: count,
        excerpt,
      });
  }
  return rows
    .sort(
      (a, b) =>
        a.started_at.localeCompare(b.started_at) ||
        a.meeting_id.localeCompare(b.meeting_id),
    )
    .slice(0, limit);
}
