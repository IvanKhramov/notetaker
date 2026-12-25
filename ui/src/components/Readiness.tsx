import { useEffect, useState } from "react";
import type { Plan, Progress } from "../api/desktop";
import { useWorkspace } from "../context";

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
    <div className="column">
      {library.ready?.map((c) => (
        <div className="item wrap" key={c.label}>
          <strong>{c.label}</strong>
          <small>
            {c.ready
              ? "Готово"
              : c.kind === "model" && progress
                ? "Загрузка"
                : /disk|permission|error/i.test(c.kind ?? "")
                  ? "Ошибка"
                  : /loading|download/i.test(c.kind ?? "")
                    ? "Загрузка"
                    : "Не установлено"}
          </small>
          {c.detail && <small>{c.detail}</small>}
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
          {!c.ready && c.action_hint && <small>{c.action_hint}</small>}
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
      ))}
      {failure && <p role="alert">Ошибка · {failure}</p>}
      {plan ? (
        <>
          <strong>
            {plan.model} ·{" "}
            {progress
              ? "Загрузка"
              : plan.missing_bytes
                ? "Не установлено"
                : "Готово"}
          </strong>
          {plan.missing_bytes > 0 && (
            <small>
              Нужно скачать {Math.ceil(plan.missing_bytes / 1048576)} МБ ·{" "}
              {plan.files
                .filter((f) => !f.installed)
                .map((f) => f.name)
                .join(", ")}
            </small>
          )}
          {progress ? (
            <>
              <progress
                aria-label="Загрузка моделей"
                max={100}
                value={progress.percent}
              />
              <button
                onClick={() =>
                  api.cancelDownload().catch((e) => fail(String(e)))
                }
              >
                Отмена
              </button>
            </>
          ) : (
            plan.missing_bytes > 0 && (
              <button onClick={download}>Скачать модели</button>
            )
          )}
        </>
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
    </div>
  );
}
