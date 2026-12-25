import { useEffect, useState, useEffectEvent } from "react";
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
    <div className="drop-zone">Отпустите файлы для импорта</div>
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
      <fieldset disabled={busy || !!results} className="column">
        <div className="line wrap">
          <button aria-pressed={!url} onClick={() => tab(false)}>
            Файлы
          </button>
          <button aria-pressed={url} onClick={() => tab(true)}>
            По ссылке (YouTube / VK / Rutube / Диск)
          </button>
        </div>
        {!url && api.pickImportFiles && (
          <button
            onClick={() =>
              api.pickImportFiles!()
                .then((list) =>
                  setFiles((old) => [old, ...list].filter(Boolean).join("\n")),
                )
                .catch((e) => fail(String(e)))
            }
          >
            Выбрать файлы
          </button>
        )}
        {!url && api.demo && (
          <input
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
              : "Перетащите файлы в окно или вставьте полные пути по одному на строку"
          }
          value={url ? links : files}
          onChange={(e) => (url ? setLinks : setFiles)(e.target.value)}
        />
        <div className="line wrap">
          <Choices
            label="Папка импорта"
            options={["", ...library.folders]}
            value={dest}
            change={setDest}
          />
          <ModeInfo {...mode} />
        </div>
        {(url || network) &&
          mode.result?.effective_mode.toLowerCase() === "local" && (
            <small role="alert">
              Даже в Local для загрузки ссылки потребуется сеть. Сервис увидит
              запрос.
            </small>
          )}
        <label>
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
        return (
          <div className="item wrap" key={s}>
            <span className="grow">{s}</span>
            <small className={r?.error ? "danger" : ""}>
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
              <progress max={100} value={p.percent} />
            )}
          </div>
        );
      })}
      {failure && <p role="alert">{failure}</p>}
      {results ? (
        <button onClick={close}>Готово</button>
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
    </Modal>
  );
}
