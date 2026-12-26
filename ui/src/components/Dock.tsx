import { TemplateSelect, useMode, ModeInfo } from "./Preflight";
import { useState, type RefObject } from "react";
import {
  AudioLines,
  ChevronDown,
  Mic,
  MicOff,
  Pause,
  Play,
  Square,
  PanelTop,
  ArrowUp,
  Copy,
  Repeat2,
  Sparkles,
  Trash2,
} from "lucide-react";
import { clock, type ChatMessage, type Preflight } from "../model";
import { Choices, Meter, Prose, Modal } from "./Common";
import { useWorkspace } from "../context";

export function Recorder({
  options,
  change,
  pause,
  stop,
  busy,
}: {
  options: Preflight;
  change: (p: Preflight) => void;
  pause: () => void;
  stop: () => void;
  busy: boolean;
}) {
  const {
    library,
    recording: r,
    current,
    create,
    open,
    api,
    mute,
    discard,
    error,
  } = useWorkspace();
  const [expanded, expand] = useState(false);
  const [pill, show] = useState(false);
  const [confirmId, confirm] = useState<string>();
  const mode = useMode(options.folder, options.app, options.template);
  if (r) {
    const inputs = (
      <div className="line dock-group">
        <strong className="record-clock">
          <span className={r.paused ? "live-dot paused" : "live-dot"} />
          {clock(r.elapsed)}
        </strong>
        <div className="levels">
          <Meter name="Микрофон" value={r.mic} />
          <Meter name="Система" value={r.system} />
        </div>
        <button
          className="mute"
          disabled={busy}
          aria-pressed={!!r.mic_muted}
          onClick={mute}
        >
          {r.mic_muted ? <MicOff /> : <Mic />}
          {r.mic_muted ? "Включить микрофон" : "Выключить микрофон"}
        </button>
      </div>
    );
    const controls = (
      <>
        <button
          className="muted"
          disabled={busy}
          onClick={() => (r.elapsed > 15 ? confirm(r.id) : discard())}
        >
          Отменить запись
        </button>
        <button disabled={busy} onClick={pause}>
          {r.paused ? <Play /> : <Pause />}
          {r.paused ? "Продолжить" : "Пауза"}
        </button>
        <button disabled={busy} className="stop" onClick={stop}>
          <Square fill="currentColor" />
          Стоп
        </button>
      </>
    );
    return (
      <div className="record-dock">
        {confirmId === r.id && (
          <Modal
            title="Отменить запись и удалить аудио?"
            close={() => confirm(undefined)}
          >
            <button onClick={() => confirm(undefined)}>Оставить запись</button>
            <button
              className="danger"
              onClick={() => {
                confirm(undefined);
                discard();
              }}
            >
              Удалить запись
            </button>
          </Modal>
        )}
        {api.demo && pill && (
          <div className="pill line wrap" aria-label="Плавающий индикатор">
            {inputs}
            <div className="line dock-group">{controls}</div>
          </div>
        )}
        {r.warning && (
          <small role="alert" className="danger">
            {r.warning}
          </small>
        )}
        {!r.warning &&
          !r.paused &&
          r.elapsed > 2 &&
          ((!r.mic && !r.mic_muted) || !r.system) && (
            <small className="danger" role="alert">
              Нет сигнала · {!r.mic && !r.mic_muted ? "микрофон" : "система"}
            </small>
          )}
        <div className="line wrap active">
          {inputs}
          <div className="line dock-group">
            {controls}
            <button
              className="icon-pill"
              aria-label="Плавающий индикатор"
              aria-pressed={pill}
              onClick={() =>
                api.demo
                  ? show(!pill)
                  : api
                      .indicator(!pill)
                      .then(() => show(!pill))
                      .catch(error)
              }
            >
              <PanelTop />
            </button>
          </div>
        </div>
        {current?.id !== r.id && (
          <button className="return-recording" onClick={() => open(r.id)}>
            К записи
          </button>
        )}
      </div>
    );
  }
  return (
    <div className="preflight">
      {expanded && (
        <div className="line wrap options panel">
          <label>
            Микрофон
            <Choices
              label="Микрофон"
              options={library.microphones}
              value={options.mic}
              change={(mic) => change({ ...options, mic })}
            />
          </label>
          <label>
            Источник
            <Choices
              label="Источник"
              options={
                api.demo
                  ? ["Толк", "Zoom", "Браузер", "Только микрофон"]
                  : (library.sources ?? ["Система"])
              }
              value={options.app}
              change={(app) => change({ ...options, app })}
            />
          </label>
          <label>
            Папка
            <Choices
              label="Папка записи"
              options={["", ...library.folders]}
              value={options.folder}
              change={(folder) => change({ ...options, folder })}
            />
          </label>
          <label>
            Шаблон
            <TemplateSelect
              label="Шаблон"
              value={options.template}
              change={(template) => change({ ...options, template })}
            />
          </label>
          <span className="tag">
            {library.calendar.some((e) => e.folder === options.folder)
              ? "По правилу календаря"
              : "Как в прошлой встрече"}
          </span>
        </div>
      )}
      <div className="line ready-dock">
        <button
          className="muted"
          onClick={() => expand(!expanded)}
          aria-expanded={expanded}
        >
          <Mic />
          {options.app} · {options.folder || "Без папки"} ·{" "}
          <ModeInfo {...mode} /> ·{" "}
          {options.mic === "Без сигнала" ? "Нет сигнала" : "Готово"}
          <ChevronDown />
        </button>
        <span className="grow" />
        <button
          className="primary"
          disabled={busy}
          onClick={() => {
            expand(false);
            create();
          }}
        >
          <AudioLines />
          Записать
        </button>
      </div>
    </div>
  );
}

export function Chat({
  history,
  send,
  scope,
  onAnalyze,
  onClear,
}: {
  history: ChatMessage[];
  send: (s: string) => void;
  scope: string;
  onAnalyze?: () => void;
  onClear?: () => void;
}) {
  const { copy } = useWorkspace();
  return (
    <section className="column">
      <div className="line wrap">
        <small className="grow ellipsis" title={scope}>
          {scope}
        </small>
        {onAnalyze && (
          <button type="button" onClick={onAnalyze}>
            <Sparkles />
            Анализировать другой нейронкой
          </button>
        )}
        {onClear && history.length > 0 && (
          <button type="button" onClick={onClear}>
            <Trash2 />
            Очистить историю
          </button>
        )}
      </div>
      {!history.length && <h2>Что найти во встречах?</h2>}
      {history.map(({ question, answer }, i) => (
        <div key={i} className="answer">
          <p className="question">{question}</p>
          <Prose text={answer} />
          {answer && (
            <div className="line">
              <button onClick={() => copy(answer)}>
                <Copy />
                Копировать
              </button>
              <button onClick={() => send(question)}>
                <Repeat2 />
                Повторить
              </button>
            </div>
          )}
          {!answer && <span role="status">Готовлю ответ…</span>}
        </div>
      ))}
    </section>
  );
}
const recipes = [
  "/решения Какие решения приняли?",
  "/задачи Какие задачи ещё открыты?",
  "/итоги Кратко подведи итоги",
];
export function Composer({
  send,
  input,
  scope,
}: {
  send: (s: string) => void;
  input: RefObject<HTMLInputElement | null>;
  scope: string;
}) {
  const [value, set] = useState("");
  const [literal, escape] = useState(false);
  const suggestions =
    value.startsWith("/") && !literal
      ? recipes.filter((r) => r.startsWith(value))
      : [];
  function submit(s: string) {
    if (s.trim()) {
      send(s.trim());
      set("");
      escape(false);
    }
  }
  return (
    <form
      className="line composer"
      onSubmit={(e) => {
        e.preventDefault();
        submit(suggestions[0] ?? value);
      }}
    >
      {!!suggestions.length && (
        <div className="menu panel">
          {suggestions.map((r) => (
            <button type="button" key={r} onClick={() => submit(r)}>
              {r}
            </button>
          ))}
          <small>Esc, чтобы отправить текст как есть</small>
        </div>
      )}
      <Sparkles className="spark" />
      <input
        className="grow"
        aria-label="Спросить"
        placeholder={"Спросить · " + scope}
        ref={input}
        value={value}
        onChange={(e) => {
          set(e.target.value);
          escape(false);
        }}
        onKeyDown={(e) => {
          if (e.key === "Escape" && suggestions.length) {
            e.stopPropagation();
            escape(true);
          }
        }}
      />
      {!value && <kbd title="Команды">/</kbd>}
      <button
        className="icon-pill"
        aria-label="Отправить"
        disabled={!value.trim()}
      >
        <ArrowUp />
      </button>
    </form>
  );
}
