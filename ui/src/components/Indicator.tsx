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
    <div className="app indicator line wrap">
      {r ? (
        <>
          <strong>{clock(r.elapsed)}</strong>
          <div>
            <meter aria-label="Микрофон" value={r.mic} />
            <meter aria-label="Система" value={r.system} />
          </div>
          <button
            aria-label={
              r.mic_muted ? "Включить микрофон" : "Выключить микрофон"
            }
            onClick={() => api.mute(!r.mic_muted).catch(report)}
          >
            {r.mic_muted ? <MicOff /> : <Mic />}
          </button>
          <button
            aria-label={r.paused ? "Продолжить" : "Пауза"}
            onClick={() => api.pause(!r.paused).catch(report)}
          >
            {r.paused ? <Play /> : <Pause />}
          </button>
          <button
            aria-label="Закладка"
            onClick={() => api.bookmark().catch(report)}
          >
            <Bookmark />
          </button>
          <button
            className="danger"
            aria-label="Стоп"
            onClick={() =>
              api
                .stop()
                .then(() => api.indicator(false))
                .catch(report)
            }
          >
            <Square />
          </button>
        </>
      ) : (
        "Нет записи"
      )}
      <button
        aria-label="Скрыть"
        onClick={() => api.indicator(false).catch(report)}
      >
        <X />
      </button>
      {error && <small role="alert">{error}</small>}
    </div>
  );
}
