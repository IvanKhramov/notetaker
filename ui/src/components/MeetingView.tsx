import { useEffect, useEffectEvent, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  ArrowUpRight,
  ChevronDown,
  CloudUpload,
  Download,
  Ellipsis,
  Folder,
  Link2,
  Maximize,
  PanelRight,
  Paperclip,
  Quote,
  Sparkles,
  Trash2,
  VolumeX,
  Copy,
  X,
} from "lucide-react";
import { useWorkspace } from "../context";
import {
  applyVocabulary,
  summaryVerification,
  type SummaryVerification,
} from "../api/meetlog";
import { StatusPill } from "./Dock";
import "../styles/meetlog-ux.css";
import {
  relatedMeetings,
  scheduleRelationRead,
  type RelatedMeeting,
} from "../api/relations";
import "../styles/relations.css";
import {
  clock,
  day,
  decisions,
  prettyDate,
  steps,
  transcript,
  type Meeting,
} from "../model";
import { Editor, Find } from "./Editor";
import { TalkBar, talkTime, Transcript } from "./Transcript";
import type { QuickKind } from "../api/desktop";
import { Choices, Modal, Prose } from "./Common";
import { Template } from "./Compare";
import { AnalyzeModal } from "./AnalyzeModal";
import { FollowUpModal } from "./FollowUpModal";

function withoutAttachment(markdown: string, path: string) {
  return markdown.replace(
    /!?\[[^\]]*\]\(([^)]+)\)/g,
    (link, destination: string) => {
      try {
        return decodeURIComponent(destination).replace(/^\.\//, "") === path
          ? ""
          : link;
      } catch {
        return link;
      }
    },
  );
}
const formats = [
  "Конспект",
  "Видимый документ с заметками",
  "Решения и задачи",
  "Транскрипт",
  "Для Loop / Slack / Telegram",
];
const exportFormats = [
  ["txt", "TXT"],
  ["md", "Markdown"],
  ["srt", "SRT"],
  ["vtt", "VTT"],
  ["csv", "CSV"],
  ["json", "JSON"],
  ["html", "HTML-отчёт (печать / PDF)"],
  ["obsidian", "Obsidian Markdown"],
];
function formatted(m: Meeting, i: number) {
  switch (i) {
    case 1:
      return [m.notes, m.summary].filter(Boolean).join("\n\n");
    case 2:
      return [
        ...decisions(m),
        ...m.summary.split("\n").filter((s) => /\[[ xX]\]/.test(s)),
      ].join("\n");
    case 3:
      return transcript(m);
    case 4:
      return (
        m.title +
        "\n\n" +
        m.summary
          .replace(/^#+ /gm, "")
          .replace(/^- \[ \] /gm, "☐ ")
          .replace(/^- \[x\] /gim, "☑ ")
      );
    default:
      return m.summary;
  }
}
const modes = [
  "Объединённый конспект",
  "Править мои заметки",
  "Править конспект",
];

function Verification({ m }: { m: Meeting }) {
  const { waitForSaves } = useWorkspace();
  const saved = useEffectEvent(waitForSaves);
  const [report, setReport] = useState<SummaryVerification | null>(null);
  useEffect(() => {
    setReport(null);
    // Never display a previous verdict while the document is being saved.
    return scheduleRelationRead(
      saved,
      () => summaryVerification(m.id),
      setReport,
      () => setReport(null),
    );
  }, [m.id, m.summary, m.segments]);
  if (!report) return null;
  const flagged = report.flagged_paragraphs;
  return (
    <StatusPill
      tone={flagged ? "warning" : "verified"}
      label={flagged ? `Уточнить (${flagged})` : "Проверено"}
      title="Проверка конспекта"
    >
      <p>
        Подтверждено абзацев: {report.verified_paragraphs} из{" "}
        {report.total_paragraphs} · Уточнить: {flagged}
      </p>
      {report.ungrounded_tokens.length > 0 && (
        <div className="meetlog-issue">
          <strong>Не найдены в источниках</strong>
          <p>{report.ungrounded_tokens.join(", ")}</p>
        </div>
      )}
      {report.respelled_terms.length > 0 && (
        <div className="meetlog-issue">
          <strong>Исправлено написание</strong>
          {report.respelled_terms.map(({ original, replacement }, index) => (
            <p key={index}>
              {original} → {replacement}
            </p>
          ))}
        </div>
      )}
      {report.warnings.map((warning, index) => (
        <p key={index}>{warning}</p>
      ))}
    </StatusPill>
  );
}

function RelatedMeetings({ m }: { m: Meeting }) {
  const { library, open, waitForSaves, error } = useWorkspace();
  const [rows, setRows] = useState<RelatedMeeting[]>([]);
  const saved = useEffectEvent(waitForSaves);
  const report = useEffectEvent(error);
  const read = useEffectEvent(() => relatedMeetings(library.meetings, m.id));
  // Live transcript and progress ticks also replace the meetings array.
  // Only rescan on relevant document edits or library additions/removals.
  useEffect(() => {
    return scheduleRelationRead(saved, read, setRows, (e) => {
      setRows([]);
      report(e);
    });
  }, [
    library.meetings.length,
    m.id,
    m.title,
    m.notes,
    m.summary,
    m.folder,
    m.people,
  ]);

  if (!rows.length) return null;
  return (
    <section className="related-meetings" aria-labelledby="related-heading">
      <h3 id="related-heading">
        <Link2 />
        Похожие встречи
      </h3>
      {rows.map((row) => (
        <button
          className="related-row"
          key={row.id}
          onClick={() => open(row.id)}
        >
          <span className="grow">
            <span className="line wrap">
              <strong>{row.title}</strong>
              {row.folder && (
                <span className="relation-folder">
                  <Folder />
                  {row.folder}
                </span>
              )}
            </span>
            <span className="relation-reasons">
              {row.reasons.slice(0, 2).map((reason) => (
                <span key={reason} title={reason}>
                  {reason}
                </span>
              ))}
            </span>
          </span>
          <time dateTime={row.started_at}>
            {prettyDate(day(0, new Date(row.started_at)))}
          </time>
          <ArrowUpRight />
        </button>
      ))}
    </section>
  );
}

export function MeetingView({
  m,
  segment,
  focusMode,
  enterFocus,
}: {
  m: Meeting;
  segment?: { id: string };
  focusMode: boolean;
  enterFocus: () => void;
}) {
  const workspace = useWorkspace();
  const {
    api,
    library,
    templates,
    enqueue,
    waitForSaves,
    replace,
    policy,
    save,
    person,
    copy,
    trash,
    deleteAudio,
    merge,
    recording,
    canBack,
    canForward,
    back,
    forward,
    go,
    notify,
    error,
  } = workspace;
  const [quick, view] = useState<QuickKind>();
  const [cache, setCache] = useState<Partial<Record<QuickKind, string>>>({});
  const [pending, setPending] = useState(false);
  const [recovering, recover] = useState(false);
  const [replaying, setReplaying] = useState(false);
  async function replay() {
    setMenu("");
    setReplaying(true);
    try {
      await applyVocabulary(workspace, m);
      view(undefined);
      setCache({});
    } catch {
      // The workspace reports failed saves and replay errors.
    } finally {
      setReplaying(false);
    }
  }
  async function selectQuick(kind?: QuickKind) {
    view(kind);
    if (!kind || cache[kind] !== undefined) return;
    setPending(true);
    try {
      const result = await api.quick(m.id, kind);
      setCache((old) => ({ ...old, [kind]: result.content }));
    } catch (e) {
      view(undefined);
      error(e);
    } finally {
      setPending(false);
    }
  }
  const [mode, setMode] = useState(m.summary ? 0 : 1);
  const [menu, setMenu] = useState("");
  const [target, setTarget] = useState(segment);
  const [split, toggle] = useState(!!segment);
  const stats = useMemo(
    () => talkTime(m.segments, m.duration),
    [m.segments, m.duration],
  );
  useEffect(() => {
    setTarget(segment);
    if (segment) toggle(true);
  }, [segment]);
  const [find, setFind] = useState(false);
  const [comparison, compare] = useState(false);
  const [analyzing, setAnalyzing] = useState(false);
  const [followUp, setFollowUp] = useState(false);
  const [syncingCloud, setSyncingCloud] = useState(false);
  const [confirmAudioDelete, setConfirmAudioDelete] = useState(false);
  const [generating, setGenerating] = useState(false);
  const [oldSummary, remember] = useState<string>();
  const hadSummary = useRef(Boolean(m.summary.trim()));
  const hasAudio = Boolean(
    m.audio || m.audioTracks?.mic || m.audioTracks?.system,
  );
  const canGenerateSummary =
    !m.summary.trim() &&
    recording?.id !== m.id &&
    (m.stage === undefined || m.stage >= 4) &&
    (m.segments.length > 0 || m.notes.trim().length > 0);
  useEffect(() => {
    const nowHas = Boolean(m.summary.trim());
    if (!hadSummary.current && nowHas && mode === 1) setMode(0);
    hadSummary.current = nowHas;
  }, [m.summary, mode]);
  async function generateSummary() {
    if (generating) return;
    setGenerating(true);
    try {
      const summary = await api.generate(
        m,
        templates.find((t) => t.id === "general")?.id ?? templates[0]?.id ?? "",
      );
      save(m, { summary });
      setMode(0);
      notify("Конспект создан");
    } catch (e) {
      error(e);
    } finally {
      setGenerating(false);
    }
  }
  async function syncMeetingToCloud() {
    if (!api.cloudSyncNow || syncingCloud) return;
    setSyncingCloud(true);
    try {
      const reports = await api.cloudSyncNow({ meetingId: m.id });
      if (!reports.length) {
        notify("Сначала подключите диск в «Настройки → Подключения»");
        return;
      }
      const uploaded = reports.reduce((sum, r) => sum + r.uploaded, 0);
      const skippedLocal = reports.reduce((sum, r) => sum + r.skipped_local, 0);
      if (skippedLocal > 0 && uploaded === 0) {
        notify(
          "Local-встреча пропущена. Включите «Включая Local-встречи» в настройках диска.",
        );
      } else {
        notify(`Выгружено на диск · файлов: ${uploaded}`);
      }
    } catch (e) {
      error(e);
    } finally {
      setSyncingCloud(false);
    }
  }
  const title = useRef<HTMLInputElement>(null);
  const root = useRef<HTMLElement>(null);
  const evidence = m.segments.find((s) => s.id === m.evidence);
  useEffect(() => {
    function key(e: KeyboardEvent) {
      if (
        e.defaultPrevented ||
        e.isComposing ||
        document.querySelector("dialog[open]")
      )
        return;
      if (
        (e.metaKey || e.ctrlKey) &&
        !e.shiftKey &&
        !e.altKey &&
        (e.code === "KeyF" || e.key.toLowerCase() === "f")
      ) {
        e.preventDefault();
        setFind(true);
      }
      if (e.key === "Escape" && (menu || find || split)) {
        e.preventDefault();
        if (menu) setMenu("");
        else if (find) setFind(false);
        else toggle(false);
      }
    }
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [menu, find, split]);
  function show(name: string) {
    setMenu(menu === name ? "" : name);
  }
  const stage = m.stage;
  const recovery = (
    <button
      disabled={!!recording || recovering || replaying}
      onClick={() => {
        setMenu("");
        recover(true);
        enqueue(async () => {
          const result = await api.recover(m.id);
          replace(result, m);
          view(undefined);
          setCache({});
          notify("Распознавание завершено");
        })
          .catch(() => {})
          .finally(() => recover(false));
      }}
    >
      {recovering ? "Распознавание…" : "Распознать из аудио"}
    </button>
  );
  function exported(result: Promise<{ path: string }>) {
    setMenu("");
    result.then(({ path }) => notify("Экспорт · " + path)).catch(error);
  }
  return (
    <section
      className="workspace"
      ref={root}
      onClick={(e) => {
        if (!(e.target as Element).closest(".popup")) setMenu("");
      }}
    >
      <article className="document day-card meeting-sheet">
        <header>
          <div className="line wrap actions">
            <button
              title={
                navigator.platform.includes("Mac")
                  ? "Назад (⌘[)"
                  : "Назад (Alt+←)"
              }
              onClick={() => (canBack ? back() : go("Встречи", m.folder))}
            >
              <ArrowLeft />
              Назад
            </button>
            {canForward && (
              <button
                aria-label="Вперёд"
                title={
                  navigator.platform.includes("Mac")
                    ? "Вперёд (⌘])"
                    : "Вперёд (Alt+→)"
                }
                onClick={forward}
              >
                <ArrowRight />
              </button>
            )}
            <Choices
              label="Папка встречи"
              options={["", ...library.folders]}
              value={m.folder}
              change={(folder) => save(m, { folder })}
            />
            <span className="grow" />
            {!focusMode && (
              <button
                className="icon-pill"
                aria-label="Режим фокуса"
                title={
                  navigator.platform.includes("Mac")
                    ? "Режим фокуса (⌘⇧F)"
                    : "Режим фокуса (Ctrl+Shift+F)"
                }
                onClick={enterFocus}
              >
                <Maximize />
              </button>
            )}
            <div className="popup line split">
              <button
                disabled={!m.summary && !m.notes}
                onClick={() => copy(m.summary || m.notes)}
              >
                <Copy />
                {m.summary ? "Копировать конспект" : "Копировать заметки"}
              </button>
              <button
                aria-expanded={menu === "copy"}
                aria-label="Форматы копирования"
                onClick={() => show("copy")}
              >
                <ChevronDown />
              </button>
              {menu === "copy" && (
                <div className="menu panel">
                  <button
                    onClick={() => {
                      setMenu("");
                      setFollowUp(true);
                    }}
                  >
                    Follow-up
                  </button>
                  <button
                    onClick={() => {
                      setMenu("");
                      api.clean(m.id).then(copy).catch(error);
                    }}
                  >
                    Очистить текст для отправки
                  </button>
                  {formats.map((s, i) => (
                    <button
                      key={s}
                      onClick={() => {
                        copy(formatted(m, i));
                        setMenu("");
                      }}
                    >
                      {s}
                    </button>
                  ))}
                </div>
              )}
            </div>
            <div className="popup">
              <button
                aria-expanded={menu === "export"}
                onClick={() => show("export")}
              >
                <Download />
                Экспорт
              </button>
              {menu === "export" && (
                <div className="menu panel">
                  {exportFormats.map(([format, label]) => (
                    <button
                      key={format}
                      onClick={() =>
                        exported(
                          waitForSaves().then(() =>
                            api.exportText(m.id, format),
                          ),
                        )
                      }
                    >
                      {label}
                    </button>
                  ))}
                  <strong className="menu-label">Аудио WAV</strong>
                  {(["all", "system", "mic"] as const).map((channel, i) => (
                    <button
                      key={channel}
                      disabled={
                        !api.demo &&
                        !m.audioTracks?.mic &&
                        !m.audioTracks?.system &&
                        m.audio !== "available"
                      }
                      onClick={() => exported(api.exportWav(m.id, channel))}
                    >
                      {["Все", "Собеседники", "Я"][i]}
                    </button>
                  ))}
                </div>
              )}
            </div>
            <button aria-pressed={split} onClick={() => toggle(!split)}>
              <PanelRight />
              Транскрипт
            </button>
            <div className="popup">
              <button
                className="icon-pill"
                aria-label="Ещё"
                aria-expanded={menu === "more"}
                onClick={() => show("more")}
              >
                <Ellipsis />
              </button>
              {menu === "more" && (
                <div className="menu panel">
                  <button
                    onClick={() => {
                      title.current?.select();
                      setMenu("");
                    }}
                  >
                    Переименовать
                  </button>
                  {recovery}
                  <button
                    disabled={
                      replaying ||
                      recovering ||
                      pending ||
                      recording?.id === m.id ||
                      (stage !== undefined && stage < 4)
                    }
                    onClick={replay}
                    title="Обновить транскрипт без повторного распознавания аудио"
                  >
                    {replaying ? "Применяю словарь…" : "Пересобрать по словарю"}
                  </button>
                  <hr />
                  {hasAudio && api.deleteAudio && (
                    <button
                      className="danger"
                      disabled={recording?.id === m.id}
                      onClick={() => {
                        setMenu("");
                        setConfirmAudioDelete(true);
                      }}
                    >
                      <VolumeX />
                      Удалить аудиозапись
                    </button>
                  )}
                  <button
                    className="danger"
                    disabled={recording?.id === m.id}
                    onClick={() => trash(m)}
                  >
                    <Trash2 />В корзину
                  </button>
                </div>
              )}
            </div>
          </div>
          <input
            className="title"
            ref={title}
            aria-label="Название встречи"
            value={m.title}
            onChange={(e) => save(m, { title: e.target.value })}
            onKeyDown={(e) => {
              if (e.key === "Enter") e.currentTarget.blur();
            }}
          />
          <div className="line meta wrap">
            <small>
              {prettyDate(m.date)} · {m.time} · {Math.ceil(m.duration / 60)} мин
            </small>
            <span className="tag">{m.hybrid ? "Гибрид" : "Локально"}</span>
            {stats.speakers.length > 0 && (
              <button
                className="talk-preview"
                title={stats.speakers
                  .map((s) => s.name + " · " + s.percent + "%")
                  .join("\n")}
                aria-label="Доли речи участников"
                aria-expanded={split}
                onClick={() => toggle(!split)}
              >
                <TalkBar speakers={stats.speakers} />
                {stats.speakers.length}
              </button>
            )}
            {m.people.map((p) => (
              <button className="tag" key={p} onClick={() => person(p)}>
                {p}
              </button>
            ))}
            {replaying && <small role="status">Применяю словарь…</small>}
            {!quick && m.summary.trim() && <Verification m={m} />}
          </div>
          {m.conflict !== undefined && (
            <button className="danger" onClick={() => merge(m)}>
              Конфликт синхронизации
            </button>
          )}
          <div className="segmented quick-views" role="tablist">
            {([undefined, "brief", "protocol", "tasks"] as const).map(
              (k, i) => (
                <button
                  role="tab"
                  aria-selected={quick === k}
                  aria-pressed={quick === k}
                  key={i}
                  disabled={pending && !!k}
                  onClick={() => selectQuick(k)}
                >
                  {["Конспект", "Кратко", "Протокол", "Задачи"][i]}
                </button>
              ),
            )}
          </div>
        </header>
        {m.unfinished && (
          <div className="item wrap">Встреча не завершена {recovery}</div>
        )}
        {quick && (
          <div>
            {pending ? (
              "Создаю…"
            ) : (
              <>
                <button onClick={() => copy(cache[quick] ?? "")}>
                  Копировать
                </button>
                <Prose text={cache[quick] ?? ""} />
              </>
            )}
          </div>
        )}
        <div hidden={!!quick}>
          {stage !== undefined && (
            <div className="steps line wrap" role="status">
              {steps.map((s, i) => (
                <span key={s} className={i <= stage ? "green" : ""}>
                  {i ? " → " : ""}
                  {s}
                </span>
              ))}
              {stage < 4 && (api.demo || m.eta !== undefined) && (
                <span>≈ {m.eta ?? (4 - stage) * 5} с</span>
              )}
            </div>
          )}
          <div className="line wrap modes">
            <Choices
              label="Режим документа"
              options={modes}
              value={modes[mode]}
              change={(s) => setMode(modes.indexOf(s))}
            />
            <button onClick={() => compare(true)}>Шаблон</button>
            {api.runAnalysis && (
              <button onClick={() => setAnalyzing(true)}>
                <Sparkles />
                Анализ другой моделью
              </button>
            )}
            {api.cloudSyncNow && !policy?.disable_cloud_sync && (
              <button
                disabled={syncingCloud}
                onClick={() => void syncMeetingToCloud()}
              >
                <CloudUpload />
                {syncingCloud ? "Выгружаю…" : "На диск"}
              </button>
            )}
            {canGenerateSummary && (
              <button
                className="primary"
                disabled={generating}
                onClick={() => void generateSummary()}
              >
                <Sparkles />
                {generating ? "Создаю конспект…" : "Создать конспект"}
              </button>
            )}
            {oldSummary !== undefined && (
              <button
                onClick={() => {
                  save(m, { summary: oldSummary });
                  remember(undefined);
                }}
              >
                Вернуть прежний
              </button>
            )}
          </div>
          {mode !== 2 && (
            <Editor
              key={"notes" + mode}
              label="Мои заметки"
              text={m.notes}
              update={(notes) => save(m, { notes })}
              readOnly={!mode}
            />
          )}
          {mode !== 1 && (
            <div className={!mode ? "ai" : ""}>
              {!mode &&
              !m.summary.trim() &&
              !m.notes.trim() &&
              (stage === undefined || stage >= 4) ? (
                <p className="muted">
                  Конспект ещё не создан. Нажмите «Создать конспект» выше.
                </p>
              ) : (
                <Editor
                  key={"summary" + mode}
                  label="Конспект"
                  text={m.summary}
                  update={(summary) => save(m, { summary })}
                  readOnly={!mode}
                />
              )}
              {evidence && !mode && (
                <div className="popup source">
                  <button onClick={() => show("quote")}>
                    <Quote />
                    Источник
                  </button>
                  {menu === "quote" && (
                    <div className="panel">
                      <p>{evidence.text}</p>
                      <button
                        onClick={() => {
                          setTarget({ id: evidence.id });
                          toggle(true);
                          setMenu("");
                        }}
                      >
                        К реплике · {clock(evidence.seconds)}
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>
          )}
        </div>
        <div className="line wrap">
          {m.attachments.map((a) => (
            <span className="line tag" key={a}>
              <Paperclip />
              {a}
              <button
                aria-label={"Удалить " + a}
                onClick={() =>
                  save(m, {
                    attachments: m.attachments.filter((x) => x !== a),
                    notes: withoutAttachment(m.notes, a),
                    summary: withoutAttachment(m.summary, a),
                  })
                }
              >
                <X />
              </button>
            </span>
          ))}
        </div>
        <RelatedMeetings key={m.id} m={m} />
      </article>
      {split && (
        <Transcript
          m={m}
          stats={stats}
          target={target}
          close={() => toggle(false)}
        />
      )}
      {find && <Find root={root} close={() => setFind(false)} />}
      {followUp && (
        <FollowUpModal
          key={m.id}
          meeting={m}
          close={() => setFollowUp(false)}
        />
      )}
      {comparison && (
        <Template
          m={m}
          close={() => compare(false)}
          apply={(summary) => {
            remember(m.summary);
            save(m, { summary });
            setMode(0);
          }}
        />
      )}
      {analyzing && (
        <AnalyzeModal
          scope={{ kind: "meeting", id: m.id }}
          scopeLabel={m.title}
          close={() => setAnalyzing(false)}
        />
      )}
      {confirmAudioDelete && (
        <Modal
          title="Удалить аудиозапись?"
          close={() => setConfirmAudioDelete(false)}
        >
          <p>
            Аудиодорожки этой встречи будут удалены с диска. Заметки, транскрипт
            и конспект останутся.
          </p>
          <div className="line">
            <span className="grow" />
            <button onClick={() => setConfirmAudioDelete(false)}>Отмена</button>
            <button
              className="danger"
              onClick={() => {
                setConfirmAudioDelete(false);
                deleteAudio(m);
              }}
            >
              <VolumeX />
              Удалить аудио
            </button>
          </div>
        </Modal>
      )}
    </section>
  );
}
