import { useEffect, useEffectEvent, useState } from "react";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { useWorkspace } from "../context";
import type { Call } from "../api/desktop";

export function Calls({
  start,
  busy,
}: {
  start: (app: string) => void;
  busy: boolean;
}) {
  const { api, library, recording, saveCalls, notify, error } = useWorkspace();
  const [call, set] = useState<Call>();
  function record(c: Call) {
    // The native source selector matches an exact process label, including its PID.
    const suffix = " (" + c.pid + ")";
    start(
      library.sources?.find((s) => s.endsWith(suffix)) ??
        (c.app.endsWith(suffix) ? c.app : c.app + suffix),
    );
  }
  const detected = useEffectEvent((c: Call, auto: boolean) => {
    if (recording || busy) return;
    if (auto) {
      set(undefined);
      record(c);
    } else if (!c.auto_record) set(c);
  });
  const notice = useEffectEvent(notify);
  const report = useEffectEvent(error);
  useEffect(() => {
    if (api.demo) return;
    const win = getCurrentWebviewWindow();
    const stops = ["call-detected", "call-auto-record"].map((type, i) =>
      win
        .listen<Call>("notetaker://" + type, (e) =>
          detected(e.payload, i === 1),
        )
        .catch(report),
    );
    stops.push(
      win
        .listen<string>("notetaker://notice", (e) => notice(e.payload))
        .catch(report),
    );
    return () => stops.forEach((stop) => void stop.then((fn) => fn?.()));
  }, [api]);
  useEffect(() => {
    if (recording) set(undefined);
  }, [recording]);
  if (!call || recording) return null;
  return (
    <div className="call-banner panel">
      <div className="line" role="status">
        <span className="live-dot" />
        <strong>Начался звонок в {call.app}</strong>
      </div>
      <div className="line">
        <button
          className="primary"
          disabled={busy}
          onClick={() => {
            set(undefined);
            record(call);
          }}
        >
          Записать
        </button>
        <button onClick={() => set(undefined)}>Пропустить</button>
      </div>
      <button
        className="muted"
        disabled={busy}
        onClick={() =>
          saveCalls(true, [
            ...new Set([
              ...(library.preferences.autoRecordApps ?? []),
              call.app,
            ]),
          ])
            .then(() => {
              set(undefined);
              record(call);
            })
            .catch(error)
        }
      >
        Всегда записывать это приложение
      </button>
    </div>
  );
}
