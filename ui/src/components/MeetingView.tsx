import { useEffect, useRef, useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  ChevronDown,
  CloudUpload,
  Ellipsis,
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
  clock,
  decisions,
  prettyDate,
  steps,
  transcript,
  type Meeting,
} from "../model";
import { Editor, Find } from "./Editor";
import { Transcript } from "./Transcript";
import { Choices, Modal } from "./Common";
import { Template } from "./Compare";
import { AnalyzeModal } from "./AnalyzeModal";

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
export function MeetingView({ m, segment }: { m: Meeting; segment?: string }) {
  const {
    api,
    library,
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
  } = useWorkspace();
  const [mode, setMode] = useState(m.summary ? 0 : 1);
  const [menu, setMenu] = useState("");
  const [target, setTarget] = useState(segment);
  const [split, toggle] = useState(!!segment);
  const [find, setFind] = useState(false);
  const [comparison, compare] = useState(false);
  const [analyzing, setAnalyzing] = useState(false);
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
      const summary = await api.generate(m, "Обычный");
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
      if (document.querySelector("dialog[open]")) return;
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "f") {
        e.preventDefault();
        setFind(true);
      }
      if (e.key === "Escape") {
        if (menu) setMenu("");
        else if (find) setFind(false);
        else toggle(false);
      }
    }
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [menu, find]);
  function show(name: string) {
    setMenu(menu === name ? "" : name);
  }
  const stage = m.stage;
  return (
    <section
      className="workspace"
      ref={root}
      onClick={(e) => {
        if (!(e.target as Element).closest(".popup")) setMenu("");
      }}
    >
      <div className="document">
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
            <div className="popup line split">
              <button onClick={() => copy(m.summary)}>
                <Copy />
                Копировать конспект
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
            <button aria-pressed={split} onClick={() => toggle(!split)}>
              <PanelRight />
              Транскрипт
            </button>
            <div className="popup">
              <button aria-label="Ещё" onClick={() => show("more")}>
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
            {m.people.map((p) => (
              <button className="tag" key={p} onClick={() => person(p)}>
                {p}
              </button>
            ))}
          </div>
          {m.conflict !== undefined && (
            <button className="danger" onClick={() => merge(m)}>
              Конфликт синхронизации
            </button>
          )}
        </header>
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
          {api.cloudSyncNow && (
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
                        setTarget(evidence.id);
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
      </div>
      {split && (
        <Transcript
          m={m}
          target={m.segments.find((s) => s.id === target)}
          close={() => toggle(false)}
        />
      )}
      {find && <Find root={root} close={() => setFind(false)} />}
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
