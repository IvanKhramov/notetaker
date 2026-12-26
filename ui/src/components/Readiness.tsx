import { useEffect, useRef, useState } from "react";
import { Channel, invoke } from "@tauri-apps/api/core";
import { Volume2 } from "lucide-react";
import {
  demoAudio,
  startAudioCheck,
  type AudioSample,
} from "../api/audioCheck";
import { Meter, SettingsCard } from "./Common";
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

type CheckView = {
  running: boolean;
  stopping?: boolean;
  sample?: AudioSample;
  error?: string;
  stopped?: boolean;
};

// The regular cleanup detaches the channel immediately. For an interactive
// stop we need its final sample, sent after the capture reservation is dropped.
function startNativeCheck(
  update: (sample: AudioSample) => void,
  fail: (message: string) => void,
) {
  let finish!: () => void;
  const finished = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const samples = new Channel<AudioSample>((sample) => {
    if (!sample.running) finish();
    update(sample);
  });
  const started = invoke<void>("start_audio_check", {
    durationSecs: 5,
    samples,
  });
  started.catch((e) => fail(String(e)));
  return async () => {
    await started;
    try {
      await invoke("stop_audio_check", { channelId: samples.id });
    } finally {
      await finished;
    }
  };
}

export function AudioCheckCard({ settings = false }: { settings?: boolean }) {
  const { recording } = useWorkspace();
  const [{ running, stopping, sample, error, stopped }, show] =
    useState<CheckView>({
      running: false,
    });
  const cancel = useRef<(() => void | Promise<void>) | undefined>(undefined);
  useEffect(
    () => () => {
      const cleanup = cancel.current;
      cancel.current = undefined;
      void cleanup?.()?.catch(() => {});
    },
    [],
  );

  function start() {
    show({ running: true });
    try {
      const begin = demoAudio() ? startAudioCheck : startNativeCheck;
      const cleanup = begin(
        (sample) => {
          if (cancel.current !== cleanup) return;
          show(
            sample.error
              ? { running: false, error: sample.summary }
              : { running: sample.running, sample },
          );
          if (!sample.running) cancel.current = undefined;
        },
        (error) => {
          if (cancel.current !== cleanup) return;
          show({ running: false, error });
          cancel.current = undefined;
        },
      );
      cancel.current = cleanup;
    } catch (e) {
      show({ running: false, error: String(e) });
    }
  }
  async function stop() {
    const cleanup = cancel.current;
    if (!cleanup) return;
    cancel.current = undefined;
    show({ running: false, stopping: true });
    try {
      await cleanup();
      show({ running: false, stopped: true });
    } catch (e) {
      show({ running: false, error: String(e) });
    }
  }

  const seconds = sample
    ? Math.ceil((sample.duration_ms - sample.elapsed_ms) / 1000)
    : 5;
  const warning = sample?.mic_clipping || sample?.mic_silent;
  const diagnostic =
    sample?.summary ||
    (sample?.mic_clipping
      ? "Клиппинг · уменьшите громкость микрофона"
      : sample?.mic_silent
        ? "Микрофон не слышен"
        : "Микрофон слышен");
  return (
    <SettingsCard
      title={settings ? "Проверить микрофон" : "Проверка звука"}
      description={
        demoAudio()
          ? "Демонстрация индикаторов. Звук не записывается."
          : "Скажите пару слов. Для проверки системного звука включите звук в другом приложении."
      }
    >
      <div className="line wrap sound-check">
        <div className="line wrap">
          <button
            className="primary"
            disabled={running || stopping || !!recording}
            onClick={start}
          >
            <Volume2 />
            {stopping
              ? "Остановка…"
              : running
                ? "Осталось " + seconds + " с"
                : "Проверить звук · 5 с"}
          </button>
          {running && <button onClick={stop}>Остановить проверку</button>}
        </div>
        <div className="levels">
          <Meter
            name="Микрофон"
            value={running && sample ? sample.mic_level : 0}
          />
          <Meter
            name="Система"
            value={running && sample ? sample.system_level : 0}
          />
        </div>
      </div>
      {error ? (
        <small role="alert" className="badge badge-error">
          {error}
        </small>
      ) : (
        <div className="line wrap" role="status">
          {stopped && <small>Проверка остановлена</small>}
          {sample &&
            (demoAudio() ? (
              <small>{sample.summary}</small>
            ) : (
              <>
                <small
                  className={
                    warning ? "badge badge-warning" : "badge badge-ready"
                  }
                >
                  {diagnostic}
                </small>
                <small
                  className={
                    sample.system_silent
                      ? "badge badge-muted"
                      : "badge badge-ready"
                  }
                >
                  {sample.system_silent
                    ? "Система · нет сигнала"
                    : "Система · сигнал есть"}
                </small>
              </>
            ))}
        </div>
      )}
    </SettingsCard>
  );
}
