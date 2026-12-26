import type { Check, Progress } from "./desktop";
import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { previewInsights, previewFollowup, previewReport } from "./preview";
import type {
  AppInfo,
  Bridge,
  CloudAuthCodeEvent,
  UpdateCheck,
} from "./bridge";
import {
  day,
  isIgnoredEvent,
  type AnalysisPresetInfo,
  type AnalysisRecord,
  type Appointment,
  type ChatMessage,
  type CloudTargetStatus,
  type LlmScenarios,
  type Meeting,
  type Preferences,
  type SyncReport,
} from "../model";

interface Detail {
  status?: string;
  meta: {
    id: string;
    title: string;
    started_at: string;
    folder?: string;
    mode: string;
    calendar_event?: { title: string; uid: string };
  };
  duration_secs: number;
  participants: string[];
  notes: string;
  enhanced: string;
  attachments: string[];
  bookmarks?: { id: string; timestamp_ms: number; label?: string | null }[];
  grouped_transcript: {
    speaker_id: string;
    speaker_name: string;
    segments: { id: string; text: string; start_ms: number; end_ms?: number }[];
  }[];
  merged_blocks: { evidence?: { segment_id: string } }[];
  sync_conflicts: { source: string; theirs: string }[];
  audio_status: string;
  audio_paths: { mic: string | null; system: string | null };
}
type Device = {
  id: string;
  name: string;
  is_default: boolean;
  channel: string;
};
type State = {
  mic_muted: boolean;
  phase: string;
  meeting_id: string;
  elapsed_ms: number;
  mic_level: number;
  system_level: number;
  channel_warnings: string[];
  milestones: string[];
  eta_secs?: number;
};
function meeting(d: Detail): Meeting {
  const meta = d.meta,
    date = new Date(meta.started_at),
    conflict = d.sync_conflicts[0];
  const segments = d.grouped_transcript.flatMap((g) =>
    g.segments.map((s) => ({
      id: s.id,
      speakerId: g.speaker_id,
      speaker: g.speaker_name,
      text: s.text,
      seconds: s.start_ms / 1000,
      endSeconds: s.end_ms == null ? undefined : s.end_ms / 1000,
    })),
  );
  const bookmarks = d.bookmarks?.map((b) => ({
    id: b.id,
    at_ms: b.timestamp_ms,
    label: b.label ?? undefined,
  }));
  // duration_secs is truncated. Keep the last partial second seekable.
  let duration = d.duration_secs;
  for (const s of segments)
    duration = Math.max(duration, s.endSeconds ?? s.seconds);
  for (const b of bookmarks ?? [])
    duration = Math.max(duration, b.at_ms / 1000);
  return {
    id: meta.id,
    title: meta.title,
    date: day(0, date),
    time: date.toTimeString().slice(0, 5),
    folder: meta.folder ?? "",
    hybrid: meta.mode === "hybrid",
    duration,
    series: meta.calendar_event?.title,
    seriesId: meta.calendar_event?.uid,
    people: d.participants,
    notes: d.notes,
    summary: d.enhanced,
    attachments: d.attachments,
    bookmarks,
    segments,
    conflict: conflict?.theirs,
    conflictField: conflict?.source === "notes.md" ? "notes" : "summary",
    evidence: d.merged_blocks.find((b) => b.evidence)?.evidence?.segment_id,
    audio: d.audio_status,
    audioTracks: {
      system: !!d.audio_paths.system,
      mic: !!d.audio_paths.mic,
    },
  };
}
const get = async (id: string) =>
  meeting(await invoke<Detail>("get_meeting", { id }));
const preferenceKey = "notetaker.preferences";
export function nativeBridge(): Bridge {
  // Delete persistent data left by older releases, including on first offline launch.
  localStorage.removeItem("notetaker.calendar.cache");
  let events: Appointment[] = [];
  let generation = 0;
  const readCachedCalendar = (ignored?: string[]) =>
    events.filter(
      (e) =>
        (!e.endMs || e.endMs > Date.now()) && !isIgnoredEvent(e.title, ignored),
    );
  function channel(update: (p: Progress) => void) {
    const progress = new Channel<Progress>();
    progress.onmessage = update;
    return progress;
  }
  let devices: Device[] = [];
  let active = "";
  let provider: string | undefined;
  let example: Meeting | undefined;
  let summaryJob:
    | { id: string; done: boolean; result?: Partial<Meeting>; err?: unknown }
    | undefined;
  return {
    demo: false,
    onMeetingImported: (receive) =>
      listen<{ id: string; title?: string }>(
        "notetaker://meeting-imported",
        ({ payload }) => receive(payload.id),
      ),
    openSettings: (uri) => invoke("open_os_settings", { uri }),
    saveDictation: (enabled, hotkey) =>
      invoke("save_dictation_config", { enabled, hotkey }),
    remote: () => invoke("get_remote_asr_config"),
    saveRemote: (config, apiKey) =>
      invoke("save_remote_asr_config", { config, apiKey }),
    pickImportFiles: () => invoke<string[]>("pick_import_files"),
    plan: (options = {}) => invoke("asr_download_plan", options),
    download: (update, options = {}) =>
      invoke("asr_download_start", { ...options, progress: channel(update) }),
    cancelDownload: () => invoke("asr_download_cancel"),
    importMedia: (options, update) =>
      invoke("import_media", { ...options, progress: channel(update) }),
    cancelImport: () => invoke("cancel_import"),
    recover: async (id) =>
      meeting(await invoke<Detail>("recover_meeting_audio", { id })),
    getMeeting: get,
    preflight: (options) => invoke("preflight_recording", options),
    saveCalls: (detectCalls, autoRecordApps) =>
      invoke("save_call_detection", { detectCalls, autoRecordApps }),
    feeds: () => invoke("list_calendar_feeds"),
    addFeed: (name, url) => invoke("add_calendar_feed", { name, url }),
    removeFeed: (id) => invoke("remove_calendar_feed", { id }),
    testFeed: (url) => invoke("test_calendar_feed", { url }),
    addTerm: (term, alias) => invoke("add_vocabulary_term", { term, alias }),
    presets: () => invoke("list_vocabulary_presets"),
    saveVocabulary: (presets, enableItn) =>
      invoke("save_vocabulary_options", { presets, enableItn }),
    clean: (id) => invoke("clean_transcript_text", { id }),
    meetingAnalytics: async (id) =>
      example?.id === id
        ? previewInsights(example)
        : invoke("meeting_analytics", { id }),
    generateFollowup: async (id, kind, offline) =>
      example?.id === id
        ? previewFollowup(example, kind, offline)
        : invoke("generate_followup", { id, kind, offline }),
    exportText: async (id, format, destPath) =>
      example?.id === id && (format === "html" || format === "obsidian")
        ? previewReport(example, format)
        : invoke("export_meeting", { id, format, destPath }),
    exportWav: (id, channel, destPath) =>
      invoke("export_meeting_wav", { id, channel, destPath }),
    renameSpeaker: (id, speakerId, name) =>
      invoke("rename_or_merge_speaker", { id, speakerId, name }),
    undoMerge: (id, undoToken) =>
      invoke("undo_speaker_merge", { id, undoToken }),
    templates: () => invoke("list_templates"),
    quick: (id, kind) => invoke("run_quick_view", { id, kind }),
    disclosure: (targetId) => invoke("cloud_preview_sync", { targetId }),
    hotkeys: () => invoke("hotkey_status"),
    saveHotkeys: ({ hotkey, recap_hotkey, bookmark_hotkey }) =>
      invoke("save_hotkeys", {
        hotkey,
        recapHotkey: recap_hotkey,
        bookmarkHotkey: bookmark_hotkey,
      }),
    indicator: (show) => invoke("toggle_indicator", { show }),
    mute: (muted) => invoke("set_mic_muted", { muted }),
    discard: () => invoke("discard_recording"),
    bookmark: () => invoke("add_bookmark"),
    mcp: (client, scopeFolder) =>
      invoke("mcp_config_snippet", { client, scopeFolder }),
    policy: () => invoke("managed_policy_status"),
    live: (id) => invoke("live_transcript", { id }),
    rehearse(update) {
      const levels = new Channel<number[]>();
      levels.onmessage = update;
      return invoke<boolean[]>("rehearse", { levels });
    },
    cancelRehearsal: () => invoke("cancel_rehearsal"),
    async calendar() {
      const request = ++generation;
      const result = await invoke<Appointment[]>("calendar_events");
      if (request === generation) events = result;
      return events;
    },
    async diagnostics() {
      const [privacy, checks] = await Promise.all([
        invoke<Record<string, string>>("privacy_summary"),
        invoke<Check[]>("readiness_checklist"),
      ]);
      return {
        privacy: [
          privacy.audio_storage,
          privacy.transcription,
          privacy.ai_processing,
          privacy.library_sync,
          privacy.ktalk_access,
        ],
        ready: checks,
      };
    },
    appInfo: () => invoke<AppInfo>("app_info"),
    setAutostart: (enabled) => invoke<boolean>("set_autostart", { enabled }),
    openLogs: () => invoke("open_logs_folder"),
    openUrl: (url) => invoke("open_external_url", { url }),
    checkUpdates: () => invoke<UpdateCheck>("check_updates"),
    installUpdate: () => invoke<string>("install_update"),
    async load() {
      const entries = await invoke<Detail[]>("list_meeting_entries");
      const meetings: Meeting[] = entries.map((entry) => {
        const m = meeting(entry);
        m.unfinished = entry.status === "unfinished";
        return m;
      });
      const folders = await invoke<string[]>("list_folders");
      const prefs = await invoke<
        Preferences & { providers: string[]; hybrid: boolean }
      >("preferences");
      const sources = await invoke<string[]>("list_sources");
      const stored = JSON.parse(localStorage.getItem(preferenceKey) ?? "{}");
      if (!prefs.providers.includes(stored.provider)) delete stored.provider;
      delete stored.calendarIgnored;
      delete stored.retentionDays;
      provider = stored.provider;
      devices = (await invoke<Device[]>("list_audio_devices"))
        .filter((d) => d.channel === "mic")
        .sort((a, b) => Number(b.is_default) - Number(a.is_default));
      const preferences = { ...prefs, ...stored };
      return {
        meetings,
        providers: prefs.providers,
        hybrid: prefs.hybrid,
        sources,
        folders: [
          ...new Set([
            ...folders,
            ...meetings.map((m) => m.folder).filter(Boolean),
          ]),
        ],
        calendar: preferences.calendar
          ? readCachedCalendar(preferences.calendarIgnored)
          : [],
        preferences,
        microphones: devices.map((d) => d.name),
      };
    },
    async example() {
      const m = meeting(await invoke<Detail>("demo_meeting"));
      example = m;
      return m;
    },
    async save(m, old) {
      if (m.id === example?.id) {
        example = m;
        return;
      }
      const id = m.id;
      if (m.conflict === undefined && old.conflict !== undefined) {
        const field = old.conflictField ?? "summary";
        await invoke("merge_conflict", {
          id,
          mine: old[field],
          theirs: old.conflict,
          text: m[field],
        });
        return;
      }
      if (m.folder !== old.folder)
        await invoke("bulk_move_folder", {
          ids: [id],
          folder: m.folder || null,
        });
      if (m.title !== old.title && m.title.trim())
        await invoke("rename_meeting", { id, title: m.title });
      if (m.notes !== old.notes)
        await invoke("save_notes", { id, notes: m.notes });
      if (m.summary !== old.summary)
        await invoke("save_summary", { id, enhanced: m.summary });
      if (m.segments !== old.segments) {
        const edits = m.segments.flatMap((s, i) => {
          const prev = old.segments[i];
          return prev && s !== prev
            ? [
                {
                  id: s.id,
                  before: prev.text,
                  text: s.text,
                  name: prev.speaker === s.speaker ? null : s.speaker,
                },
              ]
            : [];
        });
        if (edits.length) await invoke("edit_transcript", { id, edits });
      }
    },
    async preferences(p) {
      if (!p.calendar) {
        generation++;
        events = [];
      } else if (p.calendarIgnored)
        events = readCachedCalendar(p.calendarIgnored);
      provider = p.provider === "По умолчанию" ? undefined : p.provider;
      localStorage.setItem(
        preferenceKey,
        JSON.stringify({
          provider,
          name: p.name,
          dark: p.dark,
          calendar: p.calendar,
          onboarded: p.onboarded,
        }),
      );
      await invoke("save_preferences", {
        name: p.name,
        dark: p.dark,
        onboarded: p.onboarded,
        ...(p.calendarIgnored !== undefined
          ? { calendarIgnored: p.calendarIgnored }
          : {}),
      });
    },
    async folder(name) {
      await invoke("create_folder", { name });
    },
    async trash(id) {
      if (id !== example?.id) await invoke("trash_meeting", { id });
    },
    async deleteAudio(id) {
      if (id !== example?.id) await invoke("delete_meeting_audio", { id });
    },
    async setRetentionDays(days) {
      const privacy = await invoke<Record<string, string>>(
        "set_retention_days",
        { days },
      );
      return [
        privacy.audio_storage,
        privacy.transcription,
        privacy.ai_processing,
        privacy.library_sync,
        privacy.ktalk_access,
      ];
    },
    async restore(id) {
      if (id !== example?.id) await invoke("restore_trashed_meeting", { id });
    },
    async create(options, title, series, notes, record, _url, openCallLink) {
      let source = options.app;
      const pid = source.match(/ \(\d+\)$/)?.[0];
      if (record && pid)
        source =
          (await invoke<string[]>("list_sources")).find((s) =>
            s.endsWith(pid),
          ) ?? source;
      const microphone = devices.find((d) => d.name === options.mic)?.id;
      const d = await invoke<Detail>(
        record ? "start_recording" : "create_meeting",
        {
          title,
          folder: options.folder || null,
          template: options.template,
          microphone,
          source,
          series,
          notes,
          openCallLink: Boolean(openCallLink),
        },
      );
      if (record) {
        active = d.meta.id;
        summaryJob = undefined;
      }
      return meeting(d);
    },
    async status() {
      const s = await invoke<State>("recording_status");
      if (s.phase === "idle") return;
      if (s.meeting_id) active = s.meeting_id;
      return {
        id: s.meeting_id,
        elapsed: s.elapsed_ms / 1000,
        mic_muted: s.mic_muted,
        mic: s.mic_level,
        system: s.system_level,
        paused: s.phase === "paused",
        finalizing: s.phase === "finalizing",
        warning: s.channel_warnings.at(-1),
      };
    },
    async pause(paused) {
      await invoke(paused ? "pause_recording" : "resume_recording");
    },
    async stop() {
      summaryJob = undefined;
      await invoke("stop_recording");
      return { ...(await get(active)), stage: 0 };
    },
    async processing() {
      if (summaryJob && summaryJob.id === active) {
        if (!summaryJob.done) return { stage: 3, eta: undefined };
        const finished = summaryJob;
        summaryJob = undefined;
        if (finished.err) {
          throw Error(
            "Запись сохранена, конспект не создан: " + String(finished.err),
          );
        }
        return finished.result ?? { ...(await get(active)), stage: 4 };
      }
      const s = await invoke<State>("recording_status");
      if (s.meeting_id) active = s.meeting_id;
      if (s.phase === "idle") {
        if (s.channel_warnings.length && !s.milestones.includes("ready"))
          throw Error(s.channel_warnings.join("\n"));
        const latest = await get(active);
        if (
          latest.summary.trim() ||
          (latest.segments.length === 0 && !latest.notes.trim())
        ) {
          return { ...latest, stage: 4 };
        }
        const job: NonNullable<typeof summaryJob> = {
          id: active,
          done: false,
        };
        summaryJob = job;
        void invoke<{
          generated: boolean;
          skipped: boolean;
          warnings?: string[];
          meeting?: Detail;
        }>("auto_summarize", {
          id: active,
          provider,
        })
          .then((res) => {
            job.result = res.meeting
              ? { ...meeting(res.meeting), stage: 4 }
              : { ...latest, stage: 4 };
            job.done = true;
          })
          .catch((e) => {
            job.err = e;
            job.done = true;
          });
        return { ...latest, stage: 3, eta: undefined };
      }
      const stage = [
        "audio_saved",
        "transcribing",
        "diarizing",
        "summarizing",
        "ready",
      ].indexOf(s.milestones.at(-1) ?? "audio_saved");
      return { stage: Math.max(0, stage), eta: s.eta_secs };
    },
    async meetingAudio(id, channel = "all") {
      const bytes = await invoke<ArrayBuffer>("meeting_audio", { id, channel });
      return new Blob([bytes], { type: "audio/wav" });
    },
    async digest(start, end, folder) {
      return (
        await invoke<{ markdown: string }>("build_digest", {
          start,
          end,
          folder: folder || null,
        })
      ).markdown;
    },
    async ask(question, _meetings, scope) {
      return invoke<string>("ask", { question, provider, ...scope });
    },
    async chatHistory(scope) {
      return invoke<ChatMessage[]>("get_chat_history", {
        id: scope?.id ?? null,
        folder: scope?.folder ?? null,
      });
    },
    async clearChatHistory(scope) {
      await invoke("clear_chat_history", {
        id: scope?.id ?? null,
        folder: scope?.folder ?? null,
      });
    },
    async llmScenarios() {
      return invoke<LlmScenarios>("get_llm_scenarios");
    },
    async saveLlmScenarios(scenarios) {
      await invoke("save_llm_scenarios", { scenarios });
    },
    async analysisPresets() {
      return invoke<AnalysisPresetInfo[]>("analysis_presets");
    },
    async listAnalyses(id) {
      return invoke<AnalysisRecord[]>("list_analyses", { id: id ?? null });
    },
    async runAnalysis(request) {
      return invoke<AnalysisRecord>("run_analysis", { request });
    },
    async cloudTargets() {
      return invoke<CloudTargetStatus[]>("cloud_list_targets");
    },
    async cloudConnect(params) {
      const onCode = new Channel<CloudAuthCodeEvent>();
      onCode.onmessage = (payload) => params.onCode?.(payload);
      return invoke<CloudTargetStatus>("cloud_connect_browser", {
        provider: params.provider,
        label: params.label ?? null,
        remoteRoot: params.remoteRoot ?? null,
        clientId: params.clientId ?? null,
        clientSecret: params.clientSecret ?? null,
        targetId: params.targetId ?? null,
        onCode,
      });
    },
    async cloudCancelConnect() {
      await invoke("cloud_cancel_connect");
    },
    async cloudSaveTarget(target) {
      return invoke<CloudTargetStatus>("cloud_save_target", { target });
    },
    async cloudDisconnect(id) {
      await invoke("cloud_disconnect_target", { id });
    },
    async cloudSyncNow(params) {
      return invoke<SyncReport[]>("cloud_sync_now", {
        targetId: params?.targetId ?? null,
        meetingId: params?.meetingId ?? null,
      });
    },
    async names(m) {
      return invoke<string[]>("ktalk_names", { id: m.id });
    },
    async generate(m, template) {
      return invoke<string>("summary_candidate", {
        id: m.id,
        template,
        provider,
      });
    },
  };
}
