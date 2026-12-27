import { Calls } from "./components/Calls";
import { CommandPalette } from "./components/CommandPalette";
import { ShortcutsModal } from "./components/ShortcutsModal";
import { DropZone, ImportModal } from "./components/ImportModal";
import type { Template, Policy } from "./api/desktop";
import { useState, useEffect, useRef, useMemo } from "react";
import {
  ChevronLeft,
  ChevronRight,
  Keyboard,
  Minimize,
  PanelLeft,
  X,
} from "lucide-react";
import {
  bridge,
  type AppInfo,
  type Bridge,
  type UpdateAvailable,
} from "./api/bridge";
import { Modal } from "./components/Common";
import {
  isIgnoredEvent,
  normalizeIgnoredPatterns,
  tasksOf,
  type Library,
  type Meeting,
  type Appointment,
  type Preflight,
  type Recording,
  type Page,
  type ChatMessage,
  type Preferences,
} from "./model";
import { Context } from "./context";
import { Sidebar } from "./components/Sidebar";
import { Brief, LibraryHeading, LibraryView } from "./components/Library";
import { Merge } from "./components/Compare";
import { MeetingView } from "./components/MeetingView";
import { Tasks, People, Series, Digest } from "./components/Overview";
import { Settings, Onboarding } from "./components/Settings";
import { Chat, Composer, Recorder } from "./components/Dock";
import { AnalyzeModal } from "./components/AnalyzeModal";

export function App({ backend }: { backend?: Bridge }) {
  const [api] = useState(() => backend ?? bridge());
  const [initial, set] = useState<Library>();
  const [failure, fail] = useState("");
  useEffect(() => {
    api
      .load()
      .then(set)
      .catch((e) => fail(String(e)));
  }, [api]);
  if (failure)
    return <p role="alert">Не удалось открыть библиотеку. {failure}</p>;
  return initial ? (
    <Shell initial={initial} api={api} />
  ) : (
    <p role="status">Открываю библиотеку…</p>
  );
}

type Route = {
  page: Page;
  folder: string;
  id: string;
  segment?: { id: string };
  name: string;
};

function sameRoute(a: Route, b: Route) {
  return (
    a.page === b.page &&
    a.folder === b.folder &&
    a.id === b.id &&
    a.segment?.id === b.segment?.id &&
    a.name === b.name
  );
}

function Shell({ initial, api }: { initial: Library; api: Bridge }) {
  const [library, set] = useState(initial);
  const initialRoute: Route = { page: "Встречи", folder: "", id: "", name: "" };
  const [nav, setNav] = useState<{ entries: Route[]; index: number }>({
    entries: [initialRoute],
    index: 0,
  });
  const navRef = useRef(nav);
  const navId = useRef(
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID()
      : String(Math.random()),
  );
  const route = nav.entries[nav.index];
  const { page, folder, id, segment, name } = route;
  const canBack = nav.index > 0;
  const canForward = nav.index < nav.entries.length - 1;
  const [brief, prepare] = useState<Appointment>();
  const [conflict, merge] = useState<Meeting>();
  const [onboarding, welcome] = useState(!initial.preferences.onboarded);
  const [appInfo, setAppInfo] = useState<AppInfo>();
  const [update, setUpdate] = useState<UpdateAvailable>();
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [calendarBusy, setCalendarBusy] = useState(false);
  const [hidden, hide] = useState(false);
  const [palette, showPalette] = useState(false);
  const [shortcuts, showShortcuts] = useState(false);
  const [focusMode, setFocusMode] = useState(false);
  useEffect(() => setFocusMode(false), [page, id]);
  function toggleSidebar() {
    if (focusMode) {
      setFocusMode(false);
      hide(false);
    } else hide((v) => !v);
  }
  const [toast, message] = useState<{ text: string; undo?: () => void }>();
  const [saved, status] = useState("Сохранено");
  const [busy, lock] = useState(false);
  const [recording, record] = useState<Recording>();
  const [options, configure] = useState<Preflight>({
    mic: library.microphones[0],
    app: api.demo ? "Толк" : "Система",
    folder: library.folders[0] ?? "",
    template: "",
  });
  const [templates, setTemplates] = useState<Template[]>([]);
  const [policy, setPolicy] = useState<Policy>();
  const [paths, importPaths] = useState<string[]>();
  const [diagnosticVersion, recheck] = useState(0);
  const templateRequest = useRef(0);
  async function reloadTemplates() {
    const request = ++templateRequest.current;
    const raw = await api.templates();
    const list = Array.isArray(raw) ? raw : [];
    if (request !== templateRequest.current) return;
    setTemplates(list);
    configure((old) => ({
      ...old,
      template: list.some((t) => t.id === old.template)
        ? old.template
        : (list.find((t) => t.id === "general")?.id ?? list[0]?.id ?? ""),
    }));
  }
  useEffect(() => {
    reloadTemplates().catch(error);
    api.policy().then(setPolicy).catch(error);
  }, [api]);
  async function addImported(ids: string[]) {
    const list = await Promise.all(ids.map((id) => api.getMeeting(id)));
    set((old) => ({
      ...old,
      meetings: [...list, ...old.meetings.filter((m) => !ids.includes(m.id))],
    }));
  }
  useEffect(() => {
    if (!api.onMeetingImported) return;
    let active = true;
    const subscription = api
      .onMeetingImported((id) => {
        if (active) addImported([id]).catch(error);
      })
      .catch(error);
    return () => {
      active = false;
      void subscription.then((stop) => stop?.());
    };
  }, [api]);
  useEffect(() => {
    configure((old) => ({
      ...old,
      folder: folder || initial.folders[0] || "",
    }));
  }, [folder, initial]);
  async function saveCalls(detectCalls: boolean, autoRecordApps: string[]) {
    await api.saveCalls(detectCalls, autoRecordApps);
    set((old) => ({
      ...old,
      preferences: { ...old.preferences, detectCalls, autoRecordApps },
    }));
  }
  const [history, chat] = useState<Record<string, ChatMessage[]>>({});
  const [analyzeChatOpen, setAnalyzeChatOpen] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (page === "Чат" && !focusMode) input.current?.focus();
  }, [page, focusMode]);
  const queue = useRef(Promise.resolve());
  const pendingSaves = useRef(new Set<Promise<void>>());
  const replayLock = useRef(false);
  const [replaying, setReplaying] = useState(false);
  const folderMoveSeqRef = useRef(new Map<string, number>());
  const confirmedFolderRef = useRef(new Map<string, string>());
  const folderBatch = useRef<
    { before: Meeting; next: Meeting; revision: number }[]
  >([]);
  const tasks = useMemo(
    () => library.meetings.flatMap(tasksOf),
    [library.meetings],
  );
  const current = library.meetings.find((m) => m.id === id);
  // A diarized speaker may not appear in the calendar's participant list.
  // Include those meetings on the profile without rewriting stored attendees.
  const visibleLibrary = useMemo(() => {
    if (page !== "Люди") return library;
    return {
      ...library,
      meetings: library.meetings.map((m) => ({
        ...m,
        people: [
          ...new Set([
            ...m.people,
            ...m.segments.map((s) => s.speaker).filter(Boolean),
          ]),
        ],
      })),
    };
  }, [library, page]);
  const scope = current?.title || folder || "Вся библиотека";
  const scopeKey = id ? "meeting:" + id : "folder:" + folder;

  useEffect(() => {
    if (!api.chatHistory) return;
    let cancelled = false;
    api
      .chatHistory({ id: id || undefined, folder: folder || undefined })
      .then((entries) => {
        if (cancelled || !entries.length) return;
        chat((old) =>
          old[scopeKey]?.length ? old : { ...old, [scopeKey]: entries },
        );
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [api, id, folder, scopeKey]);

  function notify(text: string) {
    message({ text });
  }
  function error(e: unknown) {
    notify(String(e));
  }
  function visit(next: Route) {
    const cur = navRef.current;
    if (sameRoute(cur.entries[cur.index], next)) {
      // A repeated transcript result should seek again without pushing history.
      if (next.segment) {
        const entries = cur.entries.slice();
        entries[cur.index] = next;
        navRef.current = { ...cur, entries };
        setNav(navRef.current);
      }
      return;
    }
    const entries = [...cur.entries.slice(0, cur.index + 1), next];
    const index = entries.length - 1;
    navRef.current = { entries, index };
    setNav(navRef.current);
    try {
      window.history.pushState({ navId: navId.current, idx: index }, "");
    } catch {
      // Non-history environments keep using the in-memory stack.
    }
  }
  function step(delta: -1 | 1) {
    const cur = navRef.current;
    const index = cur.index + delta;
    if (index < 0 || index >= cur.entries.length) return;
    navRef.current = { ...cur, index };
    setNav(navRef.current);
    try {
      window.history.go(delta);
    } catch {
      // Ignore if browser history is unavailable.
    }
  }
  const back = () => step(-1);
  const forward = () => step(1);
  useEffect(() => {
    try {
      window.history.replaceState({ navId: navId.current, idx: 0 }, "");
    } catch {
      // Ignore if browser history is unavailable.
    }
    function onPopState(e: PopStateEvent) {
      const state = e.state as { navId?: string; idx?: number } | null;
      if (state?.navId !== navId.current || typeof state.idx !== "number") {
        return;
      }
      const cur = navRef.current;
      if (
        state.idx >= 0 &&
        state.idx < cur.entries.length &&
        state.idx !== cur.index
      ) {
        navRef.current = { ...cur, index: state.idx };
        setNav(navRef.current);
      }
    }
    function onMouseDown(e: MouseEvent) {
      if (e.button === 3 || e.button === 4) e.preventDefault();
    }
    function onMouseUp(e: MouseEvent) {
      if (document.querySelector("dialog[open]")) return;
      if (e.button === 3) {
        e.preventDefault();
        step(-1);
      } else if (e.button === 4) {
        e.preventDefault();
        step(1);
      }
    }
    window.addEventListener("popstate", onPopState);
    window.addEventListener("mousedown", onMouseDown);
    window.addEventListener("mouseup", onMouseUp);
    return () => {
      window.removeEventListener("popstate", onPopState);
      window.removeEventListener("mousedown", onMouseDown);
      window.removeEventListener("mouseup", onMouseUp);
    };
  }, []);
  function go(p: Page, f = "") {
    if (p === "Поиск") {
      showPalette(true);
      return;
    }
    visit({ page: p, folder: f, id: "", name: "" });
  }
  function open(meetingId: string, s?: string) {
    // Routes and native commands can only address a meeting by ID.
    if (library.meetings.filter((m) => m.id === meetingId).length > 1) {
      notify(
        "Невозможно открыть встречу. В библиотеке несколько встреч с одинаковым идентификатором.",
      );
      return;
    }
    visit({
      page: "Встреча",
      folder: navRef.current.entries[navRef.current.index].folder,
      id: meetingId,
      segment: s ? { id: s } : undefined,
      name: "",
    });
  }
  function showExample() {
    if (!api.example) {
      open("demo");
      return;
    }
    api
      .example()
      .then((m) => {
        set((old) => ({
          ...old,
          meetings: [m, ...old.meetings.filter((item) => item.id !== m.id)],
        }));
        open(m.id);
      })
      .catch(error);
  }
  function person(personName: string) {
    visit({ page: "Люди", folder: "", id: "", name: personName });
  }
  function enqueue(work: () => Promise<void>) {
    status("Сохранение…");
    const next = queue.current.then(work);
    pendingSaves.current.add(next);
    const queued = next.then(
      () => {
        if (queue.current === queued) status("Сохранено");
      },
      (e) => {
        status("Ошибка сохранения");
        error(e);
      },
    );
    void queued.finally(() => {
      pendingSaves.current.delete(next);
    });
    queue.current = queued;
    return next;
  }
  // Both entry points share a lock, including while navigating between them.
  // Acquire it synchronously so no transcript edit can join the queue behind replay.
  async function runReplay(work: () => Promise<void>) {
    if (replayLock.current) return;
    replayLock.current = true;
    setReplaying(true);
    try {
      await waitForSaves();
      await enqueue(work);
    } finally {
      replayLock.current = false;
      setReplaying(false);
    }
  }
  async function waitForSaves() {
    // The queue recovers after each error, so its tail alone can hide a failed edit.
    while (pendingSaves.current.size) await Promise.all(pendingSaves.current);
  }
  useEffect(() => {
    if (!api.appInfo) return;
    let cancelled = false;
    api
      .appInfo()
      .then((info) => {
        if (cancelled) return;
        setAppInfo(info);
        if (info.update_error) notify(info.update_error);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [api]);
  useEffect(() => {
    if (!api.checkUpdates || !policy || policy.disable_auto_updates) return;
    let cancelled = false;
    api
      .checkUpdates()
      .then((res) => {
        if (!cancelled && res.available) setUpdate(res.available);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [api, policy]);
  function checkUpdatesNow() {
    if (!api.checkUpdates || checkingUpdates) return;
    setCheckingUpdates(true);
    api
      .checkUpdates()
      .then((res) => {
        if (res.available) {
          setUpdate(res.available);
        } else {
          notify(`Установлена последняя версия ${res.current_version}.`);
        }
      })
      .catch(() =>
        notify(
          "Не удалось проверить обновления. Проверьте соединение и повторите.",
        ),
      )
      .finally(() => setCheckingUpdates(false));
  }
  function toggleAutostart(enabled: boolean) {
    if (!api.setAutostart) return;
    api
      .setAutostart(enabled)
      .then((actual) =>
        setAppInfo((old) => (old ? { ...old, autostart: actual } : old)),
      )
      .catch(error);
  }
  function installAvailableUpdate() {
    if (!api.installUpdate || installingUpdate) return;
    setInstallingUpdate(true);
    api
      .installUpdate()
      .then((msg) => {
        notify(msg);
        setUpdate(undefined);
      })
      .catch(error)
      .finally(() => setInstallingUpdate(false));
  }
  useEffect(() => {
    if (!api.diagnostics) return;
    let cancelled = false;
    api
      .diagnostics()
      .then(({ privacy, ready }) => {
        if (!cancelled) set((old) => ({ ...old, privacy, ready }));
      })
      .catch((e) => {
        if (!cancelled)
          set((old) => ({
            ...old,
            ready: [
              {
                label: "Диагностика",
                ready: false,
                kind: "error",
                detail: String(e),
              },
            ],
          }));
      });
    return () => {
      cancelled = true;
    };
  }, [api, diagnosticVersion]);
  function loadCalendar(manual: boolean) {
    if (!api.calendar || !library.preferences.calendar) return;
    setCalendarBusy(true);
    api
      .calendar()
      .then((calendar) => {
        set((old) =>
          !old.preferences.calendar ||
          JSON.stringify(old.calendar) === JSON.stringify(calendar)
            ? old
            : { ...old, calendar },
        );
      })
      .catch((e) => {
        if (manual) error(e);
      })
      .finally(() => setCalendarBusy(false));
  }
  useEffect(() => {
    if (!library.preferences.calendar || !api.calendar) return;
    let cancelled = false;
    const refresh = () => {
      api.calendar!()
        .then((calendar) => {
          if (cancelled) return;
          set((old) =>
            !old.preferences.calendar ||
            JSON.stringify(old.calendar) === JSON.stringify(calendar)
              ? old
              : { ...old, calendar },
          );
        })
        .catch(() => undefined);
    };
    refresh();
    const poll = setInterval(refresh, 5 * 60 * 1000);
    const prune = setInterval(() => {
      const now = Date.now();
      set((old) => {
        const active = old.calendar.filter((e) => !e.endMs || e.endMs > now);
        return active.length === old.calendar.length
          ? old
          : { ...old, calendar: active };
      });
    }, 60 * 1000);
    return () => {
      cancelled = true;
      clearInterval(poll);
      clearInterval(prune);
    };
  }, [api, library.preferences.calendar]);
  function settings(changes: Partial<Preferences>) {
    const normalized =
      changes.calendarIgnored !== undefined
        ? normalizeIgnoredPatterns(changes.calendarIgnored)
        : undefined;
    const preferences = {
      ...library.preferences,
      ...changes,
      ...(normalized !== undefined ? { calendarIgnored: normalized } : {}),
    };
    set((old) => ({
      ...old,
      preferences,
      calendar: !preferences.calendar
        ? []
        : normalized !== undefined
          ? old.calendar.filter((e) => !isIgnoredEvent(e.title, normalized))
          : old.calendar,
    }));
    enqueue(() => api.preferences(preferences))
      .then(() => {
        if (normalized !== undefined && preferences.calendar && api.calendar) {
          loadCalendar(false);
        }
      })
      .catch(() => {});
  }
  function ignoreCalendarEvent(title: string) {
    const pattern = title.trim();
    if (!pattern) return;
    const previous = library.preferences.calendarIgnored ?? [];
    const next = normalizeIgnoredPatterns([...previous, pattern]);
    const previousCalendar = library.calendar;
    settings({ calendarIgnored: next });
    message({
      text: `«${pattern}» скрыта из календаря и не будет записываться`,
      undo: () => {
        set((old) => ({ ...old, calendar: previousCalendar }));
        settings({ calendarIgnored: previous });
      },
    });
  }
  function replace(m: Meeting, before?: Meeting) {
    set((old) => ({
      ...old,
      meetings: old.meetings.map((item) => {
        if (item.id !== m.id) return item;
        if (!before || item === before) return m;
        // Recovery and speaker IPC can finish while the user is still typing.
        // Keep newer local edits until the queued saves have drained.
        const previous = new Map(before.segments.map((s) => [s.id, s.text]));
        const edits = new Map(
          item.segments
            .filter((s) => s.text !== previous.get(s.id))
            .map((s) => [s.id, s.text]),
        );
        return {
          ...m,
          notes: item.notes === before.notes ? m.notes : item.notes,
          summary: item.summary === before.summary ? m.summary : item.summary,
          title: item.title === before.title ? m.title : item.title,
          folder: item.folder === before.folder ? m.folder : item.folder,
          segments: m.segments.map((s) =>
            edits.has(s.id) ? { ...s, text: edits.get(s.id)! } : s,
          ),
        };
      }),
    }));
  }
  function save(m: Meeting, changes: Partial<Meeting>) {
    if (changes.segments && replayLock.current) return;
    const next = { ...m, ...changes };
    replace(next);
    if (changes.folder !== undefined && Object.keys(changes).length === 1) {
      // LibraryView calls save synchronously for each selected meeting.
      const batch = folderBatch.current;
      const revision = (folderMoveSeqRef.current.get(m.id) ?? 0) + 1;
      folderMoveSeqRef.current.set(m.id, revision);
      if (!confirmedFolderRef.current.has(m.id))
        confirmedFolderRef.current.set(m.id, m.folder);
      batch.push({ before: m, next, revision });
      if (batch.length > 1) return;
      queueMicrotask(() => {
        folderBatch.current = [];
      });
      enqueue(async () => {
        const failures: string[] = [];
        for (const { before, next, revision } of batch) {
          const folder = confirmedFolderRef.current.get(before.id)!;
          try {
            await api.save(next, { ...before, folder });
            confirmedFolderRef.current.set(before.id, next.folder);
          } catch (e) {
            failures.push(`${before.title}: ${String(e)}`);
            if (folderMoveSeqRef.current.get(before.id) !== revision) continue;
            set((old) => ({
              ...old,
              meetings: old.meetings.map((item) =>
                item.id === before.id ? { ...item, folder } : item,
              ),
            }));
          }
        }
        if (failures.length)
          throw new Error(
            `Не удалось переместить встреч · ${failures.length}. ${failures.join(" · ")}`,
          );
      });
      return;
    }
    enqueue(() => {
      // Full-document saves must not persist a failed optimistic move.
      const folder = confirmedFolderRef.current.get(m.id) ?? m.folder;
      return api.save({ ...next, folder }, { ...m, folder });
    }).catch(() => replace(m, next));
  }
  function addFolder(name: string) {
    set((old) => ({ ...old, folders: [...old.folders, name] }));
    enqueue(() => api.folder(name));
  }
  function trash(m: Meeting) {
    if (recording?.id === m.id) return;
    const wasOpen = page === "Встреча" && id === m.id;
    enqueue(() => api.trash(m.id))
      .then(() => {
        set((old) => ({
          ...old,
          meetings: old.meetings.filter((item) => item.id !== m.id),
        }));
        if (wasOpen) go("Встречи");
        message({
          text: "Встреча в корзине",
          undo: () => {
            enqueue(() => api.restore(m.id))
              .then(() => {
                set((old) => ({ ...old, meetings: [m, ...old.meetings] }));
                if (wasOpen) open(m.id);
              })
              .catch(error);
          },
        });
      })
      .catch(error);
  }
  async function trashMany(list: Meeting[]) {
    const targets = list.filter((m) => m.id !== recording?.id);
    if (!targets.length) return;
    try {
      await waitForSaves();
    } catch {
      return; // enqueue already reported the failed save.
    }
    if (targets.length === 1) {
      trash(targets[0]);
      return;
    }
    // The bridge moves one meeting at a time. Keep undo available even if the batch stops early.
    const moved: Meeting[] = [];
    let failure = "";
    try {
      await enqueue(async () => {
        for (const m of targets) {
          await api.trash(m.id);
          moved.push(m);
        }
      });
    } catch (e) {
      if (!moved.length) return; // enqueue already reported the error.
      failure = " · " + String(e);
    }
    const movedIds = new Set(moved.map((m) => m.id));
    set((old) => ({
      ...old,
      meetings: old.meetings.filter((item) => !movedIds.has(item.id)),
    }));
    if (page === "Встреча" && movedIds.has(id)) go("Встречи");
    message({
      text: `В корзине встреч · ${moved.length}${failure}`,
      undo: () => restoreMany([...moved].reverse()),
    });
  }
  function restoreMany(targets: Meeting[]) {
    const failed: Meeting[] = [];
    enqueue(async () => {
      let reason = "";
      for (const m of targets) {
        try {
          await api.restore(m.id);
          set((old) => ({ ...old, meetings: [m, ...old.meetings] }));
        } catch (e) {
          failed.push(m);
          reason ||= String(e);
        }
      }
      if (failed.length) throw new Error(reason);
    }).catch((e) => {
      message({
        text: `Не удалось восстановить встреч · ${failed.length}. ${e.message}. Повторите отмену.`,
        undo: () => restoreMany(failed),
      });
    });
  }
  function deleteAudio(m: Meeting) {
    if (recording?.id === m.id || !api.deleteAudio) return;
    enqueue(() => api.deleteAudio!(m.id))
      .then(() => {
        replace({
          ...m,
          audio: undefined,
          audioTracks: { system: false, mic: false },
        });
        notify("Аудиозапись удалена, заметки и конспект сохранены");
      })
      .catch(error);
  }
  function setRetentionDays(days: number | null) {
    set((old) => ({
      ...old,
      preferences: { ...old.preferences, retentionDays: days },
    }));
    if (!api.setRetentionDays) return;
    enqueue(async () => {
      const privacy = await api.setRetentionDays!(days);
      set((old) => ({ ...old, privacy }));
    }).catch(error);
  }
  async function run(work: () => Promise<void>) {
    if (busy) return;
    lock(true);
    try {
      await queue.current;
      await work();
    } catch (e) {
      error(e);
    } finally {
      lock(false);
    }
  }
  function create(
    event?: Appointment,
    notes = "",
    start = true,
    openCallLink = false,
    app = options.app,
  ) {
    void run(async () => {
      const m = await api.create(
        { ...options, app, folder: event?.folder ?? options.folder },
        event?.title ?? "Новая встреча",
        event?.series,
        notes,
        start,
        event?.url,
        openCallLink,
      );
      set((old) => ({ ...old, meetings: [m, ...old.meetings] }));
      open(m.id);
      if (start) record(await api.status());
    });
  }
  function send(question: string) {
    visit({ ...navRef.current.entries[navRef.current.index], page: "Чат" });
    const selected = current
      ? [current]
      : library.meetings.filter((m) => !folder || m.folder === folder);
    const item = { question, answer: "" };
    chat((old) => ({ ...old, [scopeKey]: [...(old[scopeKey] ?? []), item] }));
    api
      .ask(question, selected, {
        id: id || undefined,
        folder: folder || undefined,
      })
      .catch((e) => "Не удалось получить ответ. " + String(e))
      .then((answer) => {
        chat((old) => ({
          ...old,
          [scopeKey]: old[scopeKey].map((m) =>
            m === item ? { question, answer } : m,
          ),
        }));
      });
  }
  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => message(undefined), toast.undo ? 10000 : 4500);
    return () => clearTimeout(t);
  }, [toast]);
  useEffect(() => {
    if (!recording) {
      if (api.demo) return;
      let active = true;
      async function checkTray() {
        try {
          const r = await api.status();
          if (!active || !r || r.finalizing) return;
          const meeting = await api.getMeeting(r.id);
          if (!active) return;
          set((old) =>
            old.meetings.some((m) => m.id === r.id)
              ? old
              : { ...old, meetings: [meeting, ...old.meetings] },
          );
          record(r);
        } catch {
          /* Recheck when the tray becomes available. */
        }
      }
      void checkTray();
      const timer = setInterval(checkTray, 2500);
      return () => {
        active = false;
        clearInterval(timer);
      };
    }
    let disposed = false;
    let pending = false;
    let nextTranscript = 0;
    const t = setInterval(() => {
      if (pending) return;
      pending = true;
      api
        .status()
        .then(async (r) => {
          if (disposed) return;
          if (r?.finalizing || (!r && !api.demo)) {
            record(undefined);
            set((old) => ({
              ...old,
              meetings: old.meetings.map((m) =>
                m.id === recording.id ? { ...m, stage: 0 } : m,
              ),
            }));
            return;
          }
          record(r);
          if (r && api.live && !r.paused && r.elapsed >= nextTranscript) {
            nextTranscript = r.elapsed + 3;
            const segments = await api.live(r.id);
            if (!disposed)
              set((old) => ({
                ...old,
                meetings: old.meetings.map((m) =>
                  m.id === r.id ? { ...m, segments, duration: r.elapsed } : m,
                ),
              }));
          }
          if (!r || r.paused || !api.demo) return;
          const index = Math.floor(r.elapsed / 5);
          set((old) => {
            const m = old.meetings.find((item) => item.id === r.id);
            if (!m || m.segments.length >= index) return old;
            const text = [
              "Обсудим задачи на неделю.",
              "Договорились проверить макеты.",
              "Я пришлю результаты команде.",
            ][(index - 1) % 3];
            const turn = {
              id: String(index),
              text,
              speaker: index % 2 ? "Спикер 1" : old.preferences.name,
              seconds: index * 5,
            };
            const next = { ...m, segments: [...m.segments, turn] };
            return {
              ...old,
              meetings: old.meetings.map((item) => (item === m ? next : item)),
            };
          });
        })
        .catch(error)
        .finally(() => {
          pending = false;
        });
    }, 350);
    return () => {
      disposed = true;
      clearInterval(t);
    };
  }, [api, recording?.id]);
  useEffect(() => {
    if (!api.demo) return;
    const timer = setInterval(
      () =>
        set((old) => {
          if (!old.meetings.some((m) => m.stage !== undefined && m.stage < 4))
            return old;
          return {
            ...old,
            meetings: old.meetings.map((m) => {
              if (m.stage === undefined || m.stage >= 4) return m;
              const stage = m.stage + 1;
              return {
                ...m,
                stage,
                summary:
                  stage === 4 && !m.summary
                    ? "## Итоги\n\n" +
                      (m.segments.map((s) => s.text).join(" ") ||
                        m.notes ||
                        "Нет реплик для конспекта.")
                    : m.summary,
              };
            }),
          };
        }),
      5000,
    );
    return () => clearInterval(timer);
  }, [api]);
  useEffect(() => {
    function shortcut(e: KeyboardEvent) {
      if (e.defaultPrevented || e.isComposing) return;
      if (shortcuts && e.key === "Escape") {
        e.preventDefault();
        showShortcuts(false);
        return;
      }
      if (document.querySelector("dialog[open]")) return;
      const editing =
        e.target instanceof Element &&
        e.target.closest("input, textarea, select, [contenteditable]");
      if (e.key === "?" && !editing && !e.metaKey && !e.ctrlKey && !e.altKey) {
        e.preventDefault();
        showShortcuts(true);
        return;
      }
      if (e.key === "BrowserBack") {
        e.preventDefault();
        step(-1);
        return;
      }
      if (e.key === "BrowserForward") {
        e.preventDefault();
        step(1);
        return;
      }
      const isMac = navigator.platform.includes("Mac");
      if (!isMac && e.altKey && !e.ctrlKey && !e.metaKey) {
        if (e.key === "ArrowLeft") {
          e.preventDefault();
          step(-1);
          return;
        }
        if (e.key === "ArrowRight") {
          e.preventDefault();
          step(1);
          return;
        }
      }
      if (isMac && e.metaKey && !e.ctrlKey && !e.altKey) {
        if (e.key === "[") {
          e.preventDefault();
          step(-1);
          return;
        }
        if (e.key === "]") {
          e.preventDefault();
          step(1);
          return;
        }
      }
      if (e.key === "Escape") {
        if (focusMode) setFocusMode(false);
        else if (toast) message(undefined);
        else if (page === "Поиск") go("Встречи", folder);
        else if (page === "Чат" && current) open(current.id);
        return;
      }
      if (!e.metaKey && !e.ctrlKey) return;
      const key = e.code.startsWith("Key")
        ? e.code.slice(3).toLowerCase()
        : e.key.toLowerCase();
      switch (key) {
        case "k":
          if (editing && !editing.matches('[contenteditable="false"]')) return;
          go("Поиск", folder);
          break;
        case "f":
          if (editing && !editing.matches('[contenteditable="false"]')) return;
          if (!e.shiftKey || e.altKey || page !== "Встреча" || !current) return;
          if (!e.repeat) setFocusMode((v) => !v);
          break;
        case "j":
          visit({
            ...navRef.current.entries[navRef.current.index],
            page: "Чат",
          });
          if (page === "Чат") input.current?.focus();
          break;
        case ",":
          go("Настройки");
          break;
        case "\\":
          toggleSidebar();
          break;
        default:
          return;
      }
      e.preventDefault();
    }
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, [page, folder, current, toast, shortcuts, focusMode]);
  function closeWelcome() {
    welcome(false);
    settings({ onboarded: true });
  }
  const processingId = library.meetings.find(
    (m) => m.stage !== undefined && m.stage < 4,
  )?.id;
  useEffect(() => {
    if (!api.processing || !processingId) return;
    let pending = false;
    const t = setInterval(async () => {
      if (pending) return;
      pending = true;
      try {
        const patch = await api.processing!();
        set((old) => ({
          ...old,
          meetings: old.meetings.map((m) =>
            m.id === processingId ? { ...m, ...patch } : m,
          ),
        }));
      } catch (e) {
        clearInterval(t);
        set((old) => ({
          ...old,
          meetings: old.meetings.map((m) =>
            m.id === processingId
              ? { ...m, stage: undefined, eta: undefined }
              : m,
          ),
        }));
        error(e);
      } finally {
        pending = false;
      }
    }, 1000);
    return () => clearInterval(t);
  }, [api, processingId]);
  const stop = () =>
    run(async () => {
      const result = await api.stop();
      const live = library.meetings.find((m) => m.id === result.id);
      replace(
        api.demo && live ? { ...result, segments: live.segments } : result,
      );
      record(undefined);
      if (!api.demo) await api.indicator(false);
    });
  const pause = () =>
    run(async () => {
      await api.pause(!recording!.paused);
      record(await api.status());
    });
  const copy = (s: string) => {
    if (!s) {
      notify("Нет текста для копирования");
      return;
    }
    if (!navigator.clipboard) {
      notify("Буфер обмена недоступен");
      return;
    }
    navigator.clipboard
      .writeText(s)
      .then(() => notify("Скопировано"))
      .catch(error);
  };
  return (
    <Context.Provider
      value={{
        api,
        templates,
        reloadTemplates,
        policy,
        saveCalls,
        enqueue,
        waitForSaves,
        replaying,
        runReplay,
        replace,
        refreshDiagnostics: () => recheck((n) => n + 1),
        importRecording: () => importPaths([]),
        undo: (text, undo) => message({ text, undo }),
        mute: () =>
          run(async () => {
            const mic_muted = await api.mute(!recording?.mic_muted);
            record((r) => r && { ...r, mic_muted });
          }),
        discard: () =>
          run(async () => {
            const id = await api.discard();
            record(undefined);
            if (!api.demo) void api.indicator(false).catch(error);
            if (id) {
              set((old) => ({
                ...old,
                meetings: old.meetings.filter((m) => m.id !== id),
              }));
              if (current?.id === id) go("Встречи");
            }
          }),
        library: visibleLibrary,
        tasks,
        page,
        folder,
        current,
        recording,
        canBack,
        canForward,
        back,
        forward,
        calendarBusy,
        refreshCalendar: api.calendar ? () => loadCalendar(true) : undefined,
        ignoreCalendarEvent,
        go,
        open,
        showExample,
        person,
        create,
        prepare,
        save,
        settings,
        addFolder,
        trash,
        trashMany,
        deleteAudio,
        setRetentionDays,
        merge,
        copy,
        notify,
        error,
      }}
    >
      <div
        className={focusMode ? "app focus-mode" : "app"}
        data-theme={library.preferences.dark ? "dark" : "light"}
      >
        {!hidden && <Sidebar collapse={() => hide(true)} />}
        {shortcuts && <ShortcutsModal close={() => showShortcuts(false)} />}
        {palette && (
          <CommandPalette
            close={() => showPalette(false)}
            hidden={hidden || focusMode}
            busy={busy}
            toggleSidebar={toggleSidebar}
          />
        )}
        <main>
          <header className="topbar line">
            <div className="history line">
              {hidden && !focusMode && (
                <button
                  className="icon"
                  aria-label="Показать меню"
                  onClick={() => hide(false)}
                >
                  <PanelLeft />
                </button>
              )}
              <button
                className="icon"
                aria-label="Назад по истории"
                title={
                  navigator.platform.includes("Mac")
                    ? "Назад (⌘[)"
                    : "Назад (Alt+←)"
                }
                disabled={!canBack}
                onClick={back}
              >
                <ChevronLeft />
              </button>
              <button
                className="icon"
                aria-label="Вперёд по истории"
                title={
                  navigator.platform.includes("Mac")
                    ? "Вперёд (⌘])"
                    : "Вперёд (Alt+→)"
                }
                disabled={!canForward}
                onClick={forward}
              >
                <ChevronRight />
              </button>
              {!focusMode && (
                <button
                  className="icon"
                  aria-label="Сочетания клавиш"
                  title="Сочетания клавиш (?)"
                  onClick={() => showShortcuts(true)}
                >
                  <Keyboard />
                </button>
              )}
            </div>
            {focusMode && (
              <button
                className="focus-exit"
                onClick={() => setFocusMode(false)}
              >
                <Minimize /> Выйти из фокуса <kbd>Esc</kbd>
              </button>
            )}
            {(page === "Встречи" || (page === "Встреча" && !current)) && (
              <LibraryHeading />
            )}
            {page !== "Встречи" &&
              page !== "Встреча" &&
              page !== "Настройки" && <h1 className="grow ellipsis">{page}</h1>}
          </header>
          <div className="view" key={page + folder + id}>
            {(page === "Встречи" || page === "Поиск") && <LibraryView />}
            {page === "Встреча" &&
              (current ? (
                <MeetingView
                  m={current}
                  segment={segment}
                  focusMode={focusMode}
                  enterFocus={() => setFocusMode(true)}
                />
              ) : (
                <LibraryView />
              ))}
            {page === "Задачи" && <Tasks />}
            {page === "Люди" && <People name={name} />}
            {page === "Серии" && <Series />}
            {page === "Дайджест" && <Digest />}
            {page === "Настройки" && (
              <Settings
                start={() => welcome(true)}
                saved={saved}
                appInfo={appInfo}
                checkingUpdates={checkingUpdates}
                onCheckUpdates={api.checkUpdates ? checkUpdatesNow : undefined}
                onToggleAutostart={
                  api.setAutostart ? toggleAutostart : undefined
                }
              />
            )}
            {page === "Чат" && (
              <>
                <Chat
                  history={history[scopeKey] ?? []}
                  scope={scope}
                  send={send}
                  onAnalyze={
                    api.runAnalysis ? () => setAnalyzeChatOpen(true) : undefined
                  }
                  onClear={
                    api.clearChatHistory
                      ? () => {
                          void api
                            .clearChatHistory?.({
                              id: id || undefined,
                              folder: folder || undefined,
                            })
                            .then(() => {
                              chat((old) => ({ ...old, [scopeKey]: [] }));
                              notify("История чата очищена");
                            })
                            .catch(error);
                        }
                      : undefined
                  }
                />
                {analyzeChatOpen && (
                  <AnalyzeModal
                    scope={
                      current
                        ? { kind: "meeting", id: current.id }
                        : folder
                          ? { kind: "folder", name: folder }
                          : { kind: "all" }
                    }
                    scopeLabel={scope}
                    close={() => setAnalyzeChatOpen(false)}
                  />
                )}
              </>
            )}
          </div>
          <footer hidden={focusMode}>
            <div className="dock-shell">
              <Composer send={send} input={input} scope={scope} />
              <Recorder
                options={options}
                change={configure}
                busy={busy}
                pause={pause}
                stop={stop}
              />
            </div>
          </footer>
        </main>
        <Calls
          busy={busy}
          start={(app) => create(undefined, "", true, false, app)}
        />
        <DropZone
          demo={api.demo}
          receive={(files) => importPaths((old) => [...(old ?? []), ...files])}
          error={error}
        />
        {paths && (
          <ImportModal
            paths={paths}
            close={() => importPaths(undefined)}
            complete={addImported}
          />
        )}
        {onboarding && <Onboarding close={closeWelcome} />}
        {brief && <Brief event={brief} close={() => prepare(undefined)} />}
        {conflict && <Merge m={conflict} close={() => merge(undefined)} />}
        {update && (
          <Modal
            title={"Доступна версия " + update.version}
            close={() => {
              if (!installingUpdate) setUpdate(undefined);
            }}
          >
            <p>
              {installingUpdate
                ? "Подготовка обновления…"
                : recording || processingId
                  ? "Обновление доступно после завершения записи и обработки."
                  : update.can_auto_install
                    ? "Новая версия готова к установке."
                    : "Скачайте DMG, закройте notetaker (⌘Q) и перетащите новую версию в Applications."}
            </p>
            {update.highlights.length > 0 && (
              <ul>
                {update.highlights.map((item) => (
                  <li key={item}>{item}</li>
                ))}
              </ul>
            )}
            <div className="line wrap">
              <button
                className="primary"
                disabled={installingUpdate || !!recording || !!processingId}
                onClick={installAvailableUpdate}
              >
                {update.can_auto_install ? "Обновить" : "Скачать DMG"}
              </button>
              {api.openUrl && (
                <button
                  disabled={installingUpdate}
                  onClick={() =>
                    void api.openUrl?.(update.notes_url).catch(error)
                  }
                >
                  Что нового
                </button>
              )}
              <button
                disabled={installingUpdate}
                onClick={() => setUpdate(undefined)}
              >
                Позже
              </button>
            </div>
          </Modal>
        )}
        {toast && (
          <div className="line toast panel" role="status">
            {toast.text}
            {toast.undo && (
              <button
                onClick={() => {
                  toast.undo?.();
                  message(undefined);
                }}
              >
                Отменить
              </button>
            )}
            <button
              aria-label="Закрыть уведомление"
              onClick={() => message(undefined)}
            >
              <X />
            </button>
          </div>
        )}
      </div>
    </Context.Provider>
  );
}
