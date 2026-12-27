import { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowDown,
  BookPlus,
  Pause,
  Play,
  X,
  Copy,
  ChevronUp,
  ChevronDown,
  Search,
  Pencil,
  RotateCcw,
  RotateCw,
  ListStart,
} from "lucide-react";
import type { AudioChannel, MeetingInsights } from "../api/bridge";
import { clock, type Meeting, type Segment } from "../model";
import { useWorkspace } from "../context";

const channels = [
  ["all", "Все"],
  ["system", "Собеседники"],
  ["mic", "Я"],
] as const;

// meeting_audio writes canonical 16-bit mono WAV. Sample short windows instead
// of decoding a second full copy of a potentially hours-long recording.
function readWaveform(blob: Blob, ready: (clip: string) => void) {
  const count = 80;
  const samples = Math.floor((blob.size - 44) / 2);
  if (blob.type !== "audio/wav" || samples < count) return;
  const width = Math.min(2048, Math.floor(samples / count));
  const windows = Array.from({ length: count }, (_, i) => {
    const offset =
      44 + 2 * Math.floor(((i + 0.5) * samples) / count - width / 2);
    return blob.slice(offset, offset + width * 2);
  });
  const reader = new FileReader();
  reader.onload = () => {
    const pcm = new Int16Array(reader.result as ArrayBuffer);
    const levels = windows.map((_, i) => {
      let energy = 0;
      for (let j = 0; j < width; j++) energy += pcm[i * width + j] ** 2;
      return Math.sqrt(energy / width);
    });
    const peak = Math.max(1, ...levels);
    const edge = (side: number) =>
      levels.map(
        (level, i) =>
          (i / (count - 1)) * 100 +
          "% " +
          (50 + side * (8 + 42 * Math.sqrt(level / peak))) +
          "%",
      );
    ready("polygon(" + [...edge(-1), ...edge(1).reverse()].join(",") + ")");
  };
  reader.readAsArrayBuffer(new Blob(windows));
  return reader;
}

// Only split intervals by word count for imports without end times.
export function talkTime(segments: Segment[], duration: number) {
  const totals = new Map<string, number>();
  const blocks: { segment: Segment; start: number; end: number }[] = [];
  const ordered = [...segments].sort((a, b) => a.seconds - b.seconds);
  const end = Math.max(duration, ordered.at(-1)?.seconds ?? 0);
  for (let i = 0; i < ordered.length;) {
    const start = ordered[i].seconds;
    let next = i + 1;
    while (ordered[next]?.seconds === start) next++;
    const span = (ordered[next]?.seconds ?? end) - start;
    const group = ordered.slice(i, next);
    const weights = group.map((s) =>
      s.endSeconds == null ? s.text.match(/\S+/g)?.length || 1 : 0,
    );
    const words = weights.reduce((sum, w) => sum + w, 0);
    let offset = start;
    group.forEach((segment, j) => {
      const from = segment.endSeconds == null ? offset : start;
      const until =
        segment.endSeconds == null
          ? offset + (span * weights[j]) / words
          : Math.max(start, segment.endSeconds);
      const name = segment.speaker;
      const weight =
        segment.endSeconds == null && end === ordered[0].seconds
          ? weights[j]
          : until - from;
      totals.set(name, (totals.get(name) ?? 0) + weight);
      blocks.push({ segment, start: from, end: until });
      if (segment.endSeconds == null) offset = until;
    });
    i = next;
  }
  const total = [...totals.values()].reduce((sum, t) => sum + t, 0);
  const speakers = [...totals].map(([name, time], i) => ({
    name,
    color: "color" + (i % 6),
    percent: total ? Math.round((100 * time) / total) : 0,
    share: total ? time / total : 0,
  }));
  const colors = new Map(speakers.map((s) => [s.name, s.color]));
  return { speakers, colors, blocks };
}

export function TalkBar({
  speakers,
}: {
  speakers: ReturnType<typeof talkTime>["speakers"];
}) {
  return (
    <span className="talk-bar" aria-hidden="true">
      {speakers.map((s) => (
        <span key={s.name} className={s.color} style={{ flex: s.share }} />
      ))}
    </span>
  );
}

function findMatches(segments: Segment[], query: string) {
  const needle = query.trim().toLowerCase();
  let count = 0;
  const parts = new Map<string, { start: number; index: number }[]>();
  if (needle)
    for (const s of segments) {
      const text = s.text.toLowerCase();
      const hits = [];
      for (
        let start = text.indexOf(needle);
        start !== -1;
        start = text.indexOf(needle, start + needle.length)
      ) {
        hits.push({ start, index: count++ });
      }
      if (hits.length) parts.set(s.id, hits);
    }
  return { count, parts, length: needle.length };
}

export function Transcript({
  m,
  target,
  stats,
  close,
}: {
  m: Meeting;
  target?: { id: string };
  stats: ReturnType<typeof talkTime>;
  close: () => void;
}) {
  const {
    api,
    save,
    error,
    copy,
    enqueue,
    replace,
    undo,
    notify,
    waitForSaves,
    replaying,
  } = useWorkspace();
  const speakers = stats.speakers.map((s) => s.name);
  const [insights, setInsights] = useState<MeetingInsights>();
  useEffect(() => {
    let active = true;
    waitForSaves()
      .then(() => (active ? api.meetingAnalytics(m.id) : undefined))
      .then((result) => {
        if (active) setInsights(result);
      })
      .catch((e) => {
        if (active) error(e);
      });
    return () => {
      active = false;
    };
  }, [api, m.id, m.segments, m.bookmarks, m.summary]);
  const [speaker, highlight] = useState("");
  const [follow, setFollow] = useState(true);
  const [query, search] = useState("");
  const [position, setPosition] = useState(0);
  const match = useRef<HTMLElement>(null);
  const { count, parts, length } = useMemo(
    () => findMatches(m.segments, query),
    [m.segments, query],
  );
  const current = count ? position % count : 0;
  function move(direction: number) {
    if (count) setPosition((current + direction + count) % count);
  }
  useEffect(() => {
    match.current?.scrollIntoView({ block: "center" });
  }, [current, query, parts]);
  function marked(s: Segment) {
    const hits = parts.get(s.id);
    if (!hits) return s.text;
    const children = [];
    let at = 0;
    for (const { start, index } of hits) {
      children.push(
        s.text.slice(at, start),
        <mark
          key={index}
          ref={index === current ? match : null}
          aria-current={index === current || undefined}
        >
          {s.text.slice(start, start + length)}
        </mark>,
      );
      at = start + length;
    }
    return [...children, s.text.slice(at)];
  }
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
  const [waveform, setWaveform] = useState<string>();
  const audio = useRef<HTMLAudioElement>(null);
  const turns = useRef<HTMLDivElement>(null);
  const available = api.demo || m.audio === "available";
  useEffect(() => {
    if (!available) return;
    let reader: FileReader | undefined;
    let cancelled = false,
      objectUrl: string | undefined;
    api
      .meetingAudio(m.id, channel)
      .then((blob) => {
        if (!cancelled && blob) {
          objectUrl = URL.createObjectURL(blob);
          setUrl(objectUrl);
          reader = readWaveform(blob, setWaveform);
        }
      })
      .catch((e) => {
        if (cancelled) return;
        play(false);
        error(e);
      });
    return () => {
      cancelled = true;
      reader?.abort();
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
    setWaveform(undefined);
    setChannel(next);
  }
  function jump(seconds: number) {
    seconds = Math.min(m.duration || Infinity, Math.max(0, seconds));
    if (audio.current && url) audio.current.currentTime = seconds;
    seek(seconds);
  }
  function openChapter(seconds: number) {
    search("");
    highlight("");
    jump(seconds);
    const block =
      stats.blocks.findLast((b) => b.start <= seconds && seconds < b.end) ??
      stats.blocks.find((b) => b.start >= seconds) ??
      stats.blocks.at(-1);
    if (block)
      document
        .getElementById("turn-" + block.segment.id)
        ?.scrollIntoView({ block: "center" });
  }
  const targetTime = m.segments.find((s) => s.id === target?.id)?.seconds;
  useEffect(() => {
    if (target && targetTime !== undefined) {
      search("");
      highlight("");
      jump(targetTime);
      document
        .getElementById("turn-" + target.id)
        ?.scrollIntoView({ block: "center" });
    }
  }, [target, targetTime]);
  const activeId = stats.blocks.findLast((b) => b.start <= time && time < b.end)
    ?.segment.id;
  useEffect(() => {
    if (playing && follow && activeId && !query) {
      document.getElementById("turn-" + activeId)?.scrollIntoView({
        block: "nearest",
        behavior: window.matchMedia?.("(prefers-reduced-motion: reduce)")
          .matches
          ? "instant"
          : "smooth",
      });
    }
  }, [playing, follow, activeId, query]);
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
  async function setNames() {
    const names = await api.names(m);
    const next = {
      ...m,
      segments: m.segments.map((s, i) => ({ ...s, speaker: names[i] })),
      people: [
        ...new Set([
          ...m.people.filter((p) => !speakers.includes(p)),
          ...names,
        ]),
      ],
    };
    await api.save(next, m);
    replace(next, m);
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
        <button
          className="follow-turn"
          aria-pressed={follow}
          onClick={() => setFollow(!follow)}
        >
          <ListStart /> Следить
        </button>
        <button aria-label="Закрыть транскрипт" onClick={close}>
          <X />
        </button>
      </div>
      <div className="turn-search line">
        <Search />
        <input
          type="search"
          className="grow"
          placeholder="Найти в тексте"
          aria-label="Поиск в транскрипте"
          value={query}
          onChange={(e) => {
            search(e.target.value);
            setPosition(0);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") move(e.shiftKey ? -1 : 1);
            if (e.key === "Escape" && query) {
              e.stopPropagation();
              e.preventDefault();
              search("");
            }
          }}
        />
        <small role="status">
          {query.trim() && (count ? current + 1 : 0) + " / " + count}
        </small>
        <button
          aria-label="Предыдущее совпадение"
          disabled={!count}
          onClick={() => move(-1)}
        >
          <ChevronUp />
        </button>
        <button
          aria-label="Следующее совпадение"
          disabled={!count}
          onClick={() => move(1)}
        >
          <ChevronDown />
        </button>
      </div>
      {insights && (
        <div className="meeting-insights">
          <small>
            Слов · {insights.analytics.total_words} · Реплик ·{" "}
            {insights.analytics.total_turns} · Вопросов ·{" "}
            {insights.analytics.question_count}
          </small>
          {!!insights.chapters.length && (
            <div
              role="group"
              aria-label="Главы встречи"
              className="chapter-list"
            >
              {insights.chapters.map(({ start_ms, title }) => (
                <button
                  key={start_ms}
                  title={title}
                  onClick={() => openChapter(start_ms / 1000)}
                >
                  {clock(start_ms / 1000)} · {title}
                </button>
              ))}
            </div>
          )}
        </div>
      )}
      {!!speakers.length && (
        <div
          className="talk-distribution"
          title="Доли речи по длительности реплик"
        >
          <TalkBar speakers={stats.speakers} />
        </div>
      )}
      <div className="line wrap speakers">
        {speaker && (
          <button onClick={() => highlight("")}>
            <X /> Сбросить
          </button>
        )}
        {stats.speakers.map(({ name, color, percent }) =>
          renaming === name ? (
            <input
              key={name}
              autoFocus
              disabled={replaying}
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
                if (!replaying && next && next !== name) changeName(name, next);
                rename("");
              }}
            />
          ) : (
            <div key={name} className={"talk-pill " + color}>
              <button
                aria-pressed={speaker === name}
                onClick={() => highlight(speaker === name ? "" : name)}
              >
                {name} · {percent}%
              </button>
              <button
                aria-label={name}
                title={"Переименовать · " + name}
                disabled={replaying}
                onClick={() => rename(name)}
              >
                <Pencil />
              </button>
            </div>
          ),
        )}
        <small>
          Без имени ·{" "}
          {speakers.filter((s) => /^Спикер|^speaker/i.test(s)).length}
        </small>
        <button
          disabled={replaying}
          onClick={() => enqueue(setNames).catch(() => {})}
        >
          Имена из Толка
        </button>
      </div>
      <div className="turns" ref={turns}>
        {m.segments.map((s, i) => (
          <div
            key={s.id}
            className={
              "turn " +
              stats.colors.get(s.speaker) +
              (speaker === s.speaker ? " highlighted" : "") +
              (target?.id === s.id && time === s.seconds ? " targeted" : "")
            }
            aria-current={activeId === s.id ? "time" : undefined}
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
                  disabled={replaying}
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
                    if (!replaying && text !== s.text) {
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
                <button
                  className="turnText"
                  disabled={replaying}
                  onClick={() => edit(s.id)}
                >
                  {marked(s)}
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
        <div className="audio-position line">
          <small>{clock(time)}</small>
          <div className="audio-timeline grow">
            {m.duration > 0 && (
              <>
                <span
                  className="audio-waveform"
                  style={{ clipPath: waveform }}
                  aria-hidden="true"
                >
                  {stats.blocks.map(({ segment, start, end }) => (
                    <span
                      key={segment.id}
                      className={
                        "audio-block " + stats.colors.get(segment.speaker)
                      }
                      style={{
                        left: (start / m.duration) * 100 + "%",
                        width: ((end - start) / m.duration) * 100 + "%",
                      }}
                    />
                  ))}
                </span>
                {m.bookmarks?.map((b) => (
                  <span
                    key={b.id}
                    className="bookmark-tick"
                    title={b.label || clock(b.at_ms / 1000)}
                    style={{ left: (b.at_ms / 1000 / m.duration) * 100 + "%" }}
                  />
                ))}
                <span
                  className="audio-cursor"
                  style={{ left: (time / m.duration) * 100 + "%" }}
                />
              </>
            )}
            <input
              aria-label="Позиция аудио"
              aria-valuetext={clock(time)}
              type="range"
              min={0}
              max={m.duration}
              step="0.001"
              disabled={!m.duration}
              value={time}
              onChange={(e) => jump(+e.target.value)}
            />
          </div>
          <small>{clock(m.duration)}</small>
        </div>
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
        <div className="playback line">
          <button
            aria-label="Назад на 15 секунд"
            disabled={!m.duration}
            onClick={() => jump(time - 15)}
          >
            <RotateCcw />
            15
          </button>
          <button
            className="primary"
            disabled={!m.duration || (!url && !api.demo)}
            aria-label={playing ? "Пауза аудио" : "Воспроизвести"}
            onClick={toggle}
          >
            {playing ? <Pause /> : <Play />}
          </button>
          <button
            aria-label="Вперёд на 15 секунд"
            disabled={!m.duration}
            onClick={() => jump(time + 15)}
          >
            15
            <RotateCw />
          </button>
          <div
            className="playback-rates"
            role="group"
            aria-label="Скорость воспроизведения"
          >
            {[1, 1.25, 1.5, 2].map((value) => (
              <button
                key={value}
                aria-pressed={speed === value}
                aria-label={value + "x"}
                title={speed === value ? "Переключить скорость" : value + "×"}
                onClick={() => {
                  // Preserve the original 1 → 1.5 → 2 → 1 shortcut on the active pill.
                  const next =
                    value !== speed
                      ? value
                      : speed === 2
                        ? 1
                        : speed < 1.5
                          ? 1.5
                          : 2;
                  rate(next);
                  if (audio.current) audio.current.playbackRate = next;
                }}
              >
                {value}×
              </button>
            ))}
          </div>
        </div>
      </div>
    </aside>
  );
}
