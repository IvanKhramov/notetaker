import { useEffect, useRef, useState } from "react";
import { ArrowDown, BookPlus, Pause, Play, X, Copy } from "lucide-react";
import type { AudioChannel } from "../api/bridge";
import { clock, type Meeting, type Segment } from "../model";
import { useWorkspace } from "../context";

const channels = [
  ["all", "Все"],
  ["system", "Собеседники"],
  ["mic", "Я"],
] as const;

export function Transcript({
  m,
  target,
  close,
}: {
  m: Meeting;
  target?: Segment;
  close: () => void;
}) {
  const { api, save, error, copy, enqueue, replace, undo, notify } =
    useWorkspace();
  const speakers = [...new Set(m.segments.map((s) => s.speaker))];
  const [renaming, rename] = useState("");
  const [term, suggest] = useState<{ id: string; text: string }>();
  function changeName(name: string, next: string) {
    const speaker = m.segments.find((s) => s.speaker === name)!;
    replace({
      ...m,
      segments: m.segments.map((s) =>
        s.speaker === name ? { ...s, speaker: next } : s,
      ),
    });
    enqueue(async () => {
      const result = await api.renameSpeaker(
        m.id,
        speaker.speakerId ?? name,
        next,
      );
      replace(await api.getMeeting(m.id), m);
      const token = result.undo_token;
      if (result.merged && token)
        undo("Спикеры объединены", () => {
          void enqueue(async () => {
            await api.undoMerge(m.id, token);
            replace(await api.getMeeting(m.id), m);
          }).catch(() => {});
        });
    }).catch(() => replace(m, m));
  }
  const [editing, edit] = useState("");
  const [selected, select] = useState<string[]>([]);
  const [time, seek] = useState(0);
  const [speed, rate] = useState(1);
  const [playing, play] = useState(false);
  const [channel, setChannel] = useState<AudioChannel>("all");
  const [url, setUrl] = useState<string>();
  const audio = useRef<HTMLAudioElement>(null);
  const turns = useRef<HTMLDivElement>(null);
  const available = api.demo || m.audio === "available";
  useEffect(() => {
    if (!available) return;
    let cancelled = false,
      objectUrl: string | undefined;
    api
      .meetingAudio(m.id, channel)
      .then((blob) => {
        if (!cancelled && blob) {
          objectUrl = URL.createObjectURL(blob);
          setUrl(objectUrl);
        }
      })
      .catch((e) => {
        if (cancelled) return;
        play(false);
        error(e);
      });
    return () => {
      cancelled = true;
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [m.id, api, available, channel]);
  function switchChannel(next: AudioChannel) {
    if (next === channel) return;
    const player = audio.current;
    if (player) {
      if (player.readyState >= HTMLMediaElement.HAVE_METADATA)
        seek(player.currentTime);
      player.pause();
    }
    setUrl(undefined);
    setChannel(next);
  }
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
  }, [target?.id, target?.seconds]);
  useEffect(() => {
    if (!api.demo || !playing || url) return;
    const id = setInterval(
      () => seek((t) => Math.min(m.duration, t + 0.25 * speed)),
      250,
    );
    return () => clearInterval(id);
  }, [api.demo, playing, url, speed, m.duration]);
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
  function startPlayback(player: HTMLAudioElement) {
    player.play().catch((e) => {
      if (player !== audio.current) return;
      play(false);
      error(e);
    });
  }
  function toggle() {
    if (time >= m.duration) jump(0);
    if (url && audio.current) {
      if (playing) audio.current.pause();
      else startPlayback(audio.current);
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
                if (next && next !== name) changeName(name, next);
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
                    if (text !== s.text) {
                      suggest({
                        id: s.id,
                        text:
                          text
                            .split(/\s+/)
                            .filter((w) => !s.text.split(/\s+/).includes(w))
                            .join(" ") || text,
                      });
                      save(m, {
                        segments: m.segments.map((t) =>
                          s.id === t.id ? { ...t, text } : t,
                        ),
                      });
                    }
                    edit("");
                  }}
                />
              ) : (
                <button className="turnText" onClick={() => edit(s.id)}>
                  {s.text}
                </button>
              )}
            </div>
            {term?.id === s.id && (
              <div className="line wrap term-editor">
                <input
                  className="grow"
                  aria-label="Термин"
                  value={term.text}
                  onChange={(e) => suggest({ ...term, text: e.target.value })}
                />
                <button
                  className="outline"
                  disabled={!term.text.trim()}
                  onClick={() =>
                    api
                      .addTerm(term.text.trim())
                      .then(() => {
                        suggest(undefined);
                        notify("Термин добавлен");
                      })
                      .catch(error)
                  }
                >
                  <BookPlus /> Добавить в словарь
                </button>
              </div>
            )}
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
      {url && (
        <audio
          key={url}
          ref={audio}
          src={url}
          onLoadedMetadata={({ currentTarget }) => {
            currentTarget.currentTime = time;
            currentTarget.playbackRate = speed;
            if (playing) startPlayback(currentTarget);
          }}
          onTimeUpdate={(e) => seek(e.currentTarget.currentTime)}
          onEnded={() => play(false)}
        />
      )}
      <div className="player" role="group" aria-label="Аудио встречи">
        <div className="audioChannels" role="group" aria-label="Аудиоканал">
          {channels.map(([value, label]) => (
            <button
              key={value}
              aria-pressed={channel === value}
              disabled={
                !available ||
                (value !== "all" && m.audioTracks && !m.audioTracks[value])
              }
              onClick={() => switchChannel(value)}
            >
              {label}
            </button>
          ))}
        </div>
        <div className="line">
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
      </div>
    </aside>
  );
}
