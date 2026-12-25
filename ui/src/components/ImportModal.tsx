import { Folder, Upload, TriangleAlert } from "lucide-react";
import { useEffect, useState, useEffectEvent, useRef } from "react";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { useWorkspace } from "../context";
import { Choices, Modal } from "./Common";
import { useMode, ModeInfo } from "./Preflight";
import type { ImportResult, Progress } from "../api/desktop";

const stages: Record<string, string> = {
  start: "Подготовка",
  download: "Загрузка",
  transcribe: "Распознавание",
  done: "Готово",
  error: "Ошибка",
};
export function DropZone({
  demo,
  receive,
  error,
}: {
  demo: boolean;
  receive: (paths: string[]) => void;
  error: (e: unknown) => void;
}) {
  const [over, set] = useState(false);
  const dropped = useEffectEvent(receive);
  const report = useEffectEvent(error);
  useEffect(() => {
    if (!demo) {
      const stop = getCurrentWebview()
        .onDragDropEvent(({ payload }) => {
          set(payload.type === "enter" || payload.type === "over");
          if (payload.type === "drop") dropped(payload.paths);
        })
        .catch(report);
      return () => {
        void stop.then((fn) => fn?.());
      };
    }
    function drag(e: DragEvent) {
      if (!e.dataTransfer?.types.includes("Files")) return;
      e.preventDefault();
      set(true);
    }
    function leave(e: DragEvent) {
      if (!e.relatedTarget) set(false);
    }
    function drop(e: DragEvent) {
      e.preventDefault();
      set(false);
      const files = Array.from(e.dataTransfer?.files ?? []);
      if (files.length) dropped(files.map((f) => f.name));
    }
    window.addEventListener("dragover", drag);
    window.addEventListener("dragleave", leave);
    window.addEventListener("drop", drop);
    return () => {
      window.removeEventListener("dragover", drag);
      window.removeEventListener("dragleave", leave);
      window.removeEventListener("drop", drop);
    };
  }, [demo]);
  return over ? (
    <div className="drop-zone">
      <div className="panel">
        <Upload />
        Отпустите файлы для импорта
      </div>
    </div>
  ) : null;
}

export function ImportModal({
  paths,
  close,
  complete,
}: {
  paths: string[];
  close: () => void;
  complete: (ids: string[]) => Promise<void>;
}) {
  const { api, folder, library } = useWorkspace();
  const [dest, setDest] = useState(folder),
    [url, tab] = useState(false),
    [links, setLinks] = useState(""),
    [files, setFiles] = useState("");
  const [auto, setAuto] = useState(false),
    [busy, setBusy] = useState(false),
    [failure, fail] = useState("");
  const [progress, setProgress] = useState<Record<string, Progress>>({}),
    [results, finish] = useState<ImportResult[]>();
  const picker = useRef<HTMLInputElement>(null);
  const mode = useMode(dest);
  const sources = [
    ...new Set(
      (url ? [links] : [...paths, files])
        .flatMap((s) => s.split(/\r?\n/))
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  ];
  const network = sources.some((s) => /^https?:\/\//i.test(s));
  async function start() {
    setBusy(true);
    fail("");
    setProgress({});
    try {
      const result = await api.importMedia(
        {
          sources,
          folder: dest || undefined,
          mode: mode.result?.effective_mode,
          autoSummary: auto,
        },
        (p) => {
          const key = p.source ?? sources[p.index ?? 0];
          setProgress((old) => ({ ...old, [key]: p }));
        },
      );
      finish(result);
      await complete(
        result.flatMap((r) => (r.meeting_id ? [r.meeting_id] : [])),
      );
    } catch (e) {
      fail(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal
      title="Импортировать запись"
      close={() => {
        if (!busy) close();
      }}
    >
      <fieldset disabled={busy || !!results} className="import-form">
        <div className="segmented" role="group" aria-label="Способ импорта">
          <button aria-pressed={!url} onClick={() => tab(false)}>
            Файлы
          </button>
          <button aria-pressed={url} onClick={() => tab(true)}>
            По ссылке (YouTube / VK / Rutube / Диск)
          </button>
        </div>
        {!url && (api.pickImportFiles || api.demo) && (
          <div className="file-drop line wrap">
            <Upload />
            <span className="grow">Перетащите аудио или видео в окно</span>
            <button
              className="primary"
              onClick={() => {
                if (!api.pickImportFiles) return picker.current?.click();
                api
                  .pickImportFiles()
                  .then((list) =>
                    setFiles((old) =>
                      [old, ...list].filter(Boolean).join("\n"),
                    ),
                  )
                  .catch((e) => fail(String(e)));
              }}
            >
              Выбрать файлы
            </button>
          </div>
        )}
        {!url && api.demo && (
          <input
            ref={picker}
            hidden
            type="file"
            multiple
            accept="audio/*,video/*"
            onChange={(e) =>
              setFiles(
                Array.from(e.target.files ?? [])
                  .map((f) => f.name)
                  .join("\n"),
              )
            }
          />
        )}
        <textarea
          aria-label={url ? "Ссылки" : "Пути к файлам"}
          placeholder={
            url
              ? "Каждая ссылка с новой строки"
              : "Или вставьте полные пути по одному на строку"
          }
          value={url ? links : files}
          onChange={(e) => (url ? setLinks : setFiles)(e.target.value)}
        />
        <div className="line wrap import-options">
          <Folder />
          <Choices
            label="Папка импорта"
            options={["", ...library.folders]}
            value={dest}
            change={setDest}
          />
          <span className="badge badge-muted">
            <ModeInfo {...mode} />
          </span>
        </div>
        {(url || network) &&
          mode.result?.effective_mode.toLowerCase() === "local" && (
            <small className="notice" role="alert">
              <TriangleAlert /> Даже в Local для загрузки ссылки потребуется
              сеть. Сервис увидит запрос.
            </small>
          )}
        <label className="checkbox-item">
          <input
            type="checkbox"
            checked={auto}
            onChange={(e) => setAuto(e.target.checked)}
          />{" "}
          Создать конспект автоматически
        </label>
      </fieldset>
      {sources.map((s) => {
        const r = results?.find((r) => r.source === s),
          p = progress[s];
        const status =
          r?.error || p?.stage === "error"
            ? "error"
            : r?.meeting_id || p?.stage === "done"
              ? "ready"
              : busy && p
                ? "loading"
                : "muted";
        return (
          <div className="item wrap queue-row" key={s}>
            <span className="grow ellipsis" title={s}>
              {s}
            </span>
            <small className={"badge badge-" + status}>
              {r?.error ??
                (r?.meeting_id
                  ? "Готово"
                  : results
                    ? "Отменено"
                    : (p?.message ??
                      stages[p?.stage ?? ""] ??
                      p?.stage ??
                      "В очереди"))}
            </small>
            {busy && p && p.stage !== "done" && p.stage !== "error" && (
              <progress
                className="progress-bar"
                aria-label={"Импорт · " + s}
                max={100}
                value={p.percent}
              />
            )}
          </div>
        );
      })}
      {failure && <p role="alert">{failure}</p>}
      <div className="line dialog-actions">
        {results ? (
          <button className="primary" onClick={close}>
            Готово
          </button>
        ) : busy ? (
          <button
            onClick={() => api.cancelImport().catch((e) => fail(String(e)))}
          >
            Отмена
          </button>
        ) : (
          <button
            className="primary"
            disabled={
              !sources.length ||
              !mode.result ||
              (url && sources.some((s) => !/^https?:\/\//i.test(s)))
            }
            onClick={start}
          >
            Импортировать
          </button>
        )}
      </div>
    </Modal>
  );
}
