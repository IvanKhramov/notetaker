import { useEffect, useState } from "react";
import { Bookmark, Mic, MicOff, Pause, Play, Square, X } from "lucide-react";
import { bridge } from "../api/bridge";
import { studio, type DictationStatus } from "../api/studio";
import { clock, type Recording } from "../model";
import "../styles/studio-settings.css";

function Waveform({ level, paused }: { level: number; paused?: boolean }) {
  const amplitude = paused ? 0 : Math.min(1, Math.max(0, level));
  return (
    <span
      className="studio-wave"
      data-paused={paused || amplitude === 0}
      aria-hidden="true"
    >
      {[6, 13, 20, 12, 17, 9, 5].map((height, i) => (
        <i
          key={i}
          style={{
            height: 3 + amplitude * height,
            animationDelay: -i * 0.17 + "s",
          }}
        />
      ))}
    </span>
  );
}

export function Indicator() {
  const [api] = useState(bridge),
    [r, set] = useState<Recording>(),
    [dictation, setDictation] = useState<{
      phase: DictationStatus["phase"];
      elapsed: number;
    }>(),
    [error, fail] = useState("");
  function report(e: unknown) {
    fail(String(e));
  }
  useEffect(() => {
    let active = true,
      t: number;
    let started: number | undefined;
    async function poll() {
      try {
        const value = await api.status();
        const voice = value
          ? undefined
          : await studio.dictation().catch(() => undefined);
        if (active) {
          set(value);
          if (voice && voice.phase !== "idle") {
            started ??= Date.now();
            setDictation({
              phase: voice.phase,
              elapsed: (Date.now() - started) / 1000,
            });
          } else {
            started = undefined;
            setDictation(undefined);
          }
        }
      } catch (e) {
        report(e);
      } finally {
        if (active) t = window.setTimeout(poll, 400);
      }
    }
    void poll();
    return () => {
      active = false;
      clearTimeout(t);
    };
  }, [api]);
  return (
    <div className="app indicator" data-theme="dark" data-tauri-drag-region="">
      <div className="capsule line" data-tauri-drag-region="">
        {dictation ? (
          <>
            <span className="tag studio-accent">
              <Mic />
              Диктовка
            </span>
            <Waveform level={0.8} paused={dictation.phase !== "listening"} />
            <strong className="record-clock" data-tauri-drag-region="">
              {dictation.phase === "transcribing"
                ? "Распознаю…"
                : clock(dictation.elapsed)}
            </strong>
          </>
        ) : r ? (
          <>
            <strong className="record-clock" data-tauri-drag-region="">
              <span className={r.paused ? "live-dot paused" : "live-dot"} />
              {clock(r.elapsed)}
            </strong>
            <Waveform
              level={Math.max(r.mic_muted ? 0 : r.mic, r.system)}
              paused={r.paused}
            />
            <div className="studio-meters">
              <meter aria-label="Микрофон" value={r.mic} />
              <meter aria-label="Система" value={r.system} />
            </div>
            <button
              className="icon-pill mute"
              title={r.mic_muted ? "Микрофон выключен" : "Микрофон включён"}
              aria-pressed={!!r.mic_muted}
              aria-label={
                r.mic_muted ? "Включить микрофон" : "Выключить микрофон"
              }
              onClick={() => api.mute(!r.mic_muted).catch(report)}
            >
              {r.mic_muted ? <MicOff /> : <Mic />}
            </button>
            <button
              className="icon-pill"
              aria-pressed={!!r.paused}
              aria-label={r.paused ? "Продолжить" : "Пауза"}
              onClick={() => api.pause(!r.paused).catch(report)}
            >
              {r.paused ? <Play /> : <Pause />}
            </button>
            <button
              className="icon-pill"
              aria-label="Закладка"
              onClick={() => api.bookmark().catch(report)}
            >
              <Bookmark />
            </button>
            <button
              className="icon-pill stop"
              aria-label="Стоп"
              onClick={() =>
                api
                  .stop()
                  .then(() => api.indicator(false))
                  .catch(report)
              }
            >
              <Square fill="currentColor" />
            </button>
          </>
        ) : (
          "Нет записи"
        )}
        <button
          className="icon-pill muted"
          aria-label="Скрыть"
          onClick={() => api.indicator(false).catch(report)}
        >
          <X />
        </button>
      </div>
      {error && (
        <small className="ellipsis" title={error} role="alert">
          {error}
        </small>
      )}
    </div>
  );
}
