import { useEffect, useState } from "react";
import type { Check, Plan, Progress } from "../api/desktop";
import { useWorkspace } from "../context";

const states = {
  ready: "Готово",
  loading: "Загрузка",
  error: "Ошибка",
  muted: "Не установлено",
};

function checkStatus(check: Check, downloading: boolean) {
  if (check.ready) return "ready";
  const kind = check.kind ?? "";
  if (kind === "model" && downloading) return "loading";
  if (/disk|permission|error/i.test(kind)) return "error";
  return /loading|download/i.test(kind) ? "loading" : "muted";
}

export function Readiness() {
  const { api, library, refreshDiagnostics } = useWorkspace();
  const [plan, set] = useState<Plan>(),
    [progress, update] = useState<Progress>(),
    [failure, fail] = useState("");
  useEffect(() => {
    api
      .plan()
      .then(set)
      .catch((e) => fail(String(e)));
  }, [api]);
  async function download() {
    fail("");
    update({});
    try {
      await api.download(update);
      set(await api.plan());
      refreshDiagnostics();
    } catch (e) {
      fail(String(e));
    } finally {
      update(undefined);
    }
  }
  function permission(label: string) {
    const mic = /микрофон/i.test(label);
    const uri = navigator.platform.includes("Mac")
      ? "x-apple.systempreferences:com.apple.preference.security?Privacy_" +
        (mic ? "Microphone" : "ScreenCapture")
      : mic
        ? "ms-settings:privacy-microphone"
        : "ms-settings:sound";
    api.openSettings?.(uri).catch((e) => fail(String(e)));
  }
  return (
    <>
      {library.ready?.map((c) => {
        const status = checkStatus(c, !!progress);
        return (
          <div className="item wrap check" key={c.label}>
            <div className="grow">
              <strong>{c.label}</strong>
              {c.detail && <small>{c.detail}</small>}
              {!c.ready && c.action_hint && <small>{c.action_hint}</small>}
            </div>
            <small className={"badge badge-" + status}>{states[status]}</small>
            {!c.ready &&
              api.openSettings &&
              /Win|Mac/.test(navigator.platform) &&
              /permission|микрофон|системный звук/i.test(
                c.kind + " " + c.label,
              ) && (
                <button onClick={() => permission(c.label)}>
                  Открыть разрешения ОС
                </button>
              )}
            {!c.ready && c.kind !== "model" && (
              <button onClick={refreshDiagnostics}>
                {/disk|диск|место/i.test(c.kind + " " + c.label)
                  ? "Перепроверить место на диске"
                  : /permission|доступ/i.test(c.kind + " " + c.label)
                    ? "Проверить разрешения ОС"
                    : "Повторить проверку"}
              </button>
            )}
          </div>
        );
      })}
      {failure && <p role="alert">Ошибка · {failure}</p>}
      {plan ? (
        <div className="model-download">
          <div className="line wrap">
            <strong className="grow">
              {plan.model} ·{" "}
              {progress
                ? "Загрузка"
                : plan.missing_bytes
                  ? "Не установлено"
                  : "Готово"}
            </strong>
            {plan.missing_bytes > 0 && (
              <small className="badge badge-muted">
                Нужно скачать {Math.ceil(plan.missing_bytes / 1048576)} МБ
              </small>
            )}
          </div>
          {plan.missing_bytes > 0 && (
            <small>
              {plan.files
                .filter((f) => !f.installed)
                .map((f) => f.name)
                .join(", ")}
            </small>
          )}
          {progress ? (
            <div className="line">
              <progress
                className="progress-bar grow"
                aria-label="Загрузка моделей"
                max={100}
                value={progress.percent}
              />
              {progress.percent != null && (
                <small>{Math.round(progress.percent)}%</small>
              )}
              <button
                onClick={() =>
                  api.cancelDownload().catch((e) => fail(String(e)))
                }
              >
                Отмена
              </button>
            </div>
          ) : (
            plan.missing_bytes > 0 && (
              <button className="primary" onClick={download}>
                Скачать модели
              </button>
            )
          )}
        </div>
      ) : failure ? (
        <button
          onClick={() =>
            api
              .plan()
              .then((p) => {
                set(p);
                fail("");
              })
              .catch((e) => fail(String(e)))
          }
        >
          Повторить
        </button>
      ) : (
        <small>Проверка моделей…</small>
      )}
    </>
  );
}
