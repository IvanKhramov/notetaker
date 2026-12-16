import { useEffect, useState } from "react";
import { Copy, Sparkles } from "lucide-react";
import { useWorkspace } from "../context";
import {
  defaultExportSelection,
  everythingExportSelection,
  providers as fallbackProviders,
  type AnalysisPreset,
  type AnalysisPresetInfo,
  type AnalysisRecord,
  type AnalysisScope,
  type ExportSelection,
} from "../model";
import { Modal, Prose } from "./Common";

const defaultPresets: AnalysisPresetInfo[] = [
  {
    id: "questions_and_gaps",
    label: "Вопросы и пробелы",
    default_prompt:
      "Проанализируй все заданные вопросы, ответы из чата и материалы встреч. Выдели открытые вопросы и пробелы.",
  },
  {
    id: "risks_and_decisions",
    label: "Решения, риски и противоречия",
    default_prompt:
      "Проведи аудит принятых решений, задач и договорённостей. Выдели скрытые риски и противоречия.",
  },
  {
    id: "cross_meeting_patterns",
    label: "Паттерны и динамика",
    default_prompt:
      "Найди повторяющиеся темы, блокеры и динамику прогресса по переданным материалам.",
  },
  {
    id: "next_meeting_prep",
    label: "Подготовка к следующей встрече",
    default_prompt:
      "Подготовь повестку следующей встречи на основе прошлых итогов, задач и вопросов из чата.",
  },
  { id: "custom", label: "Свой запрос", default_prompt: "" },
];

const analysisFields: { key: keyof ExportSelection; label: string }[] = [
  { key: "summary", label: "Конспект" },
  { key: "transcript", label: "Транскрипт" },
  { key: "notes", label: "Заметки" },
  { key: "chat", label: "Вопросы и чат" },
  { key: "tasks", label: "Задачи и решения" },
  { key: "bookmarks", label: "Закладки" },
  { key: "analyses", label: "Предыдущие анализы" },
];

export function AnalyzeModal({
  scope,
  scopeLabel,
  close,
}: {
  scope: AnalysisScope;
  scopeLabel: string;
  close: () => void;
}) {
  const { api, library, copy, notify, error } = useWorkspace();
  const providerList = (library.providers ?? fallbackProviders).filter(
    (p) => p !== "По умолчанию",
  );
  const [presets, setPresets] = useState<AnalysisPresetInfo[]>(defaultPresets);
  const [preset, setPreset] = useState<AnalysisPreset>("questions_and_gaps");
  const [prompt, setPrompt] = useState(defaultPresets[0].default_prompt);
  const [selectedProvider, setSelectedProvider] = useState("");
  const [modelOverride, setModelOverride] = useState("");
  const [selection, setSelection] = useState<ExportSelection>(() => ({
    ...defaultExportSelection(),
    audio: false,
    attachments: false,
    ai_bundle: false,
  }));
  const [running, setRunning] = useState(false);
  const [saved, setSaved] = useState<AnalysisRecord[]>([]);
  const [active, setActive] = useState<AnalysisRecord>();

  const meetingId = scope.kind === "meeting" ? scope.id : undefined;

  useEffect(() => {
    let cancelled = false;
    api
      .analysisPresets?.()
      .then((list) => {
        if (!cancelled && list.length) {
          setPresets(list);
          setPrompt((prev) => prev || list[0].default_prompt);
        }
      })
      .catch(() => undefined);
    api
      .llmScenarios?.()
      .then((s) => {
        if (!cancelled && s.analysis?.provider) {
          setSelectedProvider(s.analysis.provider);
          setModelOverride(s.analysis.model ?? "");
        }
      })
      .catch(() => undefined);
    api
      .listAnalyses?.(meetingId)
      .then((items) => {
        if (!cancelled) {
          setSaved(items);
          if (items[0]) setActive(items[0]);
        }
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [api, meetingId]);

  function toggleAll(checked: boolean) {
    if (checked) {
      setSelection({
        ...everythingExportSelection(),
        audio: false,
        attachments: false,
        ai_bundle: false,
      });
    } else {
      setSelection({
        all: false,
        summary: false,
        transcript: false,
        notes: false,
        chat: false,
        tasks: false,
        bookmarks: false,
        analyses: false,
        attachments: false,
        audio: false,
        ai_bundle: false,
      });
    }
  }

  function toggleField(key: keyof ExportSelection, checked: boolean) {
    setSelection((old) => {
      const next = { ...old, [key]: checked, all: false };
      const allChecked = analysisFields.every((f) => next[f.key]);
      return { ...next, all: allChecked };
    });
  }

  function pickPreset(next: AnalysisPresetInfo) {
    setPreset(next.id);
    if (next.default_prompt) setPrompt(next.default_prompt);
  }

  async function submit() {
    if (!api.runAnalysis || running) return;
    setRunning(true);
    try {
      const currentPreset = presets.find((p) => p.id === preset);
      const record = await api.runAnalysis({
        scope,
        selection,
        preset,
        prompt,
        title:
          preset === "custom" ? "Пользовательский анализ" : currentPreset?.label,
        provider_override: selectedProvider || undefined,
        model_override: modelOverride.trim() || undefined,
        save: true,
      });
      setActive(record);
      setSaved((old) => [record, ...old.filter((r) => r.id !== record.id)]);
      notify("Анализ сохранён и готов к выгрузке на диск");
    } catch (e) {
      error(e);
    } finally {
      setRunning(false);
    }
  }

  const allSelected =
    selection.all || analysisFields.every((f) => selection[f.key]);

  return (
    <Modal title={`Анализ другой нейронкой · ${scopeLabel}`} close={close}>
      <div className="column analyze-modal">
        <div className="line wrap">
          <label className="grow">
            <small className="muted">Нейронка / провайдер</small>
            <select
              aria-label="Провайдер анализа"
              value={selectedProvider}
              onChange={(e) => setSelectedProvider(e.target.value)}
            >
              <option value="">По сценарию «Анализ» (по умолчанию)</option>
              {providerList.map((p) => (
                <option key={p} value={p}>
                  {p}
                </option>
              ))}
            </select>
          </label>
          <label className="grow">
            <small className="muted">Модель (опционально)</small>
            <input
              aria-label="Модель анализа"
              placeholder="По умолчанию для провайдера"
              value={modelOverride}
              onChange={(e) => setModelOverride(e.target.value)}
            />
          </label>
        </div>

        <div className="line wrap">
          {presets.map((p) => (
            <button
              key={p.id}
              type="button"
              aria-pressed={preset === p.id}
              onClick={() => pickPreset(p)}
            >
              {p.label}
            </button>
          ))}
        </div>

        <textarea
          aria-label="Запрос для анализа"
          rows={3}
          value={prompt}
          placeholder="Что нужно проанализировать другой нейронкой?"
          onChange={(e) => setPrompt(e.target.value)}
        />

        <div className="checkbox-grid">
          <label className="checkbox-item strong">
            <input
              type="checkbox"
              checked={allSelected}
              onChange={(e) => toggleAll(e.target.checked)}
            />
            Включить всё
          </label>
          {analysisFields.map((f) => (
            <label key={f.key} className="checkbox-item">
              <input
                type="checkbox"
                checked={selection.all || selection[f.key]}
                onChange={(e) => toggleField(f.key, e.target.checked)}
              />
              {f.label}
            </label>
          ))}
        </div>

        <div className="line">
          <span className="grow" />
          <button type="button" onClick={close}>
            Закрыть
          </button>
          <button
            type="button"
            className="primary"
            disabled={running || !api.runAnalysis}
            onClick={() => void submit()}
          >
            <Sparkles />
            {running ? "Анализирую…" : "Запустить анализ"}
          </button>
        </div>

        {active && (
          <article className="panel detail analysis-result">
            <div className="line wrap">
              <strong className="grow">
                {active.title} · {active.provider}
                {active.model ? `/${active.model}` : ""}
              </strong>
              <button
                type="button"
                onClick={() => copy(active.content)}
              >
                <Copy />
                Копировать
              </button>
            </div>
            <Prose text={active.content} />
          </article>
        )}

        {saved.length > 1 && (
          <div className="column">
            <small className="muted">Сохранённые анализы ({saved.length})</small>
            <div className="line wrap">
              {saved.map((item) => (
                <button
                  key={item.id}
                  type="button"
                  aria-pressed={active?.id === item.id}
                  onClick={() => setActive(item)}
                >
                  {item.title} · {item.provider}
                </button>
              ))}
            </div>
          </div>
        )}
      </div>
    </Modal>
  );
}
