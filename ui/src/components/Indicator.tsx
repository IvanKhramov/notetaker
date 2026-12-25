import { useEffect, useState } from "react";
import { Bookmark, Mic, MicOff, Pause, Play, Square, X } from "lucide-react";
import { bridge } from "../api/bridge";
import { clock, type Recording } from "../model";
export function Indicator() {
  const [api] = useState(bridge),
    [r, set] = useState<Recording>(),
    [error, fail] = useState("");
  function report(e: unknown) {
    fail(String(e));
  }
  useEffect(() => {
    let active = true,
      t: number;
    async function poll() {
      try {
        const value = await api.status();
        if (active) set(value);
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
        {r ? (
          <>
            <strong className="record-clock" data-tauri-drag-region="">
              <span className={r.paused ? "live-dot paused" : "live-dot"} />
              {clock(r.elapsed)}
            </strong>
            <div className="levels" data-tauri-drag-region="">
              <meter aria-label="Микрофон" value={r.mic} />
              <meter aria-label="Система" value={r.system} />
            </div>
            <button
              className="icon-pill mute"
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
