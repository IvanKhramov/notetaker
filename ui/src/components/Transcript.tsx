import { useEffect, useRef, useState } from "react";
import { ArrowDown, Pause, Play, X, Copy } from "lucide-react";
import { clock, type Meeting, type Segment } from "../model";
import { useWorkspace } from "../context";

export function Transcript({
  m,
  target,
  close,
}: {
  m: Meeting;
  target?: Segment;
  close: () => void;
}) {
  const { api, save, error, copy } = useWorkspace();
  const speakers = [...new Set(m.segments.map((s) => s.speaker))];
  const [renaming, rename] = useState("");
  const [editing, edit] = useState("");
  const [selected, select] = useState<string[]>([]);
  const [time, seek] = useState(0);
  const [speed, rate] = useState(1);
  const [playing, play] = useState(false);
  const [url, setUrl] = useState<string>();
  const audio = useRef<HTMLAudioElement>(null);
  const turns = useRef<HTMLDivElement>(null);
  useEffect(() => {
    let cancelled = false,
      objectUrl: string | undefined;
    api
      .audio(m)
      .then((blob) => {
        if (!cancelled && blob) {
          objectUrl = URL.createObjectURL(blob);
          setUrl(objectUrl);
        }
      })
      .catch(error);
    return () => {
      cancelled = true;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [m.id, api]);
  function jump(seconds: number) {
    if (audio.current && url) audio.current.currentTime = seconds;
    seek(seconds);
  }
  useEffect(() => {
    if (target) {
      jump(target.seconds);
      document
        .getElementById("turn-" + target.id)
        ?.scrollIntoView({ block: "center" });
    }
  }, [target, url]);
  useEffect(() => {
    if (!playing || url) return;
    const id = setInterval(
      () => seek((t) => Math.min(m.duration, t + 0.25 * speed)),
      250,
    );
    return () => clearInterval(id);
  }, [playing, url, speed, m.duration]);
  useEffect(() => {
    if (playing && time >= m.duration) play(false);
  }, [time, m.duration, playing]);
  function setNames(names: string[]) {
    save(m, {
      segments: m.segments.map((s, i) => ({ ...s, speaker: names[i] })),
      people: [
        ...new Set([
          ...m.people.filter((p) => !speakers.includes(p)),
          ...names,
        ]),
      ],
    });
  }
  function toggle() {
    if (time >= m.duration) jump(0);
    if (url && audio.current) {
      if (playing) audio.current.pause();
      else
        audio.current.play().catch((e) => {
          play(false);
          error(e);
        });
    }
    play(!playing);
  }
  return (
    <aside className="transcript" aria-label="Транскрипт">
      <div className="line">
        <h3 className="grow">Транскрипт</h3>
        <button aria-label="Закрыть транскрипт" onClick={close}>
          <X />
        </button>
      </div>
      <div className="line wrap speakers">
        {speakers.map((name, i) =>
          renaming === name ? (
            <input
              key={name}
              autoFocus
              aria-label="Имя спикера"
              defaultValue={name}
              onKeyDown={(e) => {
                if (e.key === "Enter") e.currentTarget.blur();
                if (e.key === "Escape") {
                  e.currentTarget.value = name;
                  rename("");
                }
              }}
              onBlur={(e) => {
                const next = e.target.value.trim();
                if (next && next !== name)
                  setNames(
                    m.segments.map((s) =>
                      s.speaker === name ? next : s.speaker,
                    ),
                  );
                rename("");
              }}
            />
          ) : (
            <button
              key={name}
              className={"speaker color" + (i % 4)}
              onClick={() => rename(name)}
            >
              {name}
            </button>
          ),
        )}
        <small>
          Без имени ·{" "}
          {speakers.filter((s) => /^Спикер|^speaker/i.test(s)).length}
        </small>
        <button onClick={() => api.names(m).then(setNames).catch(error)}>
          Имена из Толка
        </button>
      </div>
      <div className="turns" ref={turns}>
        {m.segments.map((s, i) => (
          <div
            key={s.id}
            className={
              "turn color" +
              (speakers.indexOf(s.speaker) % 4) +
              (target?.id === s.id ? " match" : "")
            }
            id={"turn-" + s.id}
          >
            {s.speaker !== m.segments[i - 1]?.speaker && (
              <strong>{s.speaker}</strong>
            )}
            <div className="line">
              <input
                aria-label={"Выбрать реплику " + clock(s.seconds)}
                type="checkbox"
                checked={selected.includes(s.id)}
                onChange={(e) =>
                  select(
                    e.target.checked
                      ? [...selected, s.id]
                      : selected.filter((id) => id !== s.id),
                  )
                }
              />
              <button className="stamp" onClick={() => jump(s.seconds)}>
                {clock(s.seconds)}
              </button>
              {editing === s.id ? (
                <textarea
                  autoFocus
                  aria-label="Текст реплики"
                  defaultValue={s.text}
                  onKeyDown={(e) => {
                    if (e.key === "Escape") {
                      e.currentTarget.value = s.text;
                      edit("");
                    } else if (e.key === "Enter" && !e.shiftKey)
                      e.currentTarget.blur();
                  }}
                  onBlur={(e) => {
                    const text = e.target.value;
                    if (text !== s.text)
                      save(m, {
                        segments: m.segments.map((t) =>
                          s.id === t.id ? { ...t, text } : t,
                        ),
                      });
                    edit("");
                  }}
                />
              ) : (
                <button className="turnText" onClick={() => edit(s.id)}>
                  {s.text}
                </button>
              )}
            </div>
          </div>
        ))}
        {!m.segments.length && (
          <p className="muted">Здесь появятся реплики встречи.</p>
        )}
      </div>
      <div className="line wrap jump">
        {!!selected.length && (
          <button
            onClick={() =>
              copy(
                m.segments
                  .filter((s) => selected.includes(s.id))
                  .map((s) => s.text)
                  .join("\n"),
              )
            }
          >
            <Copy />
            {selected.length}
          </button>
        )}
        <button
          className="outline"
          onClick={() =>
            turns.current?.lastElementChild?.scrollIntoView({ block: "end" })
          }
        >
          <ArrowDown />К последней реплике
        </button>
      </div>
      <audio
        ref={audio}
        src={url}
        onTimeUpdate={(e) => seek(e.currentTarget.currentTime)}
        onEnded={() => play(false)}
      />
      <div className="line player" aria-label="Аудио Opus">
        <button
          disabled={!m.duration || (!url && !api.demo)}
          aria-label={playing ? "Пауза аудио" : "Воспроизвести"}
          onClick={toggle}
        >
          {playing ? <Pause /> : <Play />}
        </button>
        <small>{clock(time)}</small>
        <input
          aria-label="Позиция аудио"
          className="grow"
          type="range"
          min={0}
          max={m.duration}
          value={time}
          onChange={(e) => jump(+e.target.value)}
        />
        <button
          onClick={() => {
            const next = speed === 2 ? 1 : speed + 0.5;
            rate(next);
            if (audio.current) audio.current.playbackRate = next;
          }}
        >
          {speed}x
        </button>
      </div>
    </aside>
  );
}
