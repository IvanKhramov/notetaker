import {
  Guard,
  DesktopSettings,
  CaptureSettings,
  Feeds,
  Vocabulary,
} from "./DesktopSettings";
import { useState, useEffect, useRef } from "react";
import { AudioCheckCard, Readiness } from "./Readiness";
import {
  AudioLines,
  BookOpen,
  Cable,
  FileText,
  Mic,
  Search,
  Shield,
  SlidersHorizontal,
  X,
} from "lucide-react";
import type { AppInfo } from "../api/bridge";
import { applyVocabulary } from "../api/meetlog";
import { useWorkspace } from "../context";
import { providers, type LlmScenarios } from "../model";
import { Choices, Modal, SettingsCard } from "./Common";
import { CloudSyncSettings } from "./CloudSyncSettings";
import { TemplateStudio } from "./TemplateStudio";
import "../styles/studio-settings.css";
import "../styles/meetlog-ux.css";

const categories = [
  {
    name: "Основные",
    icon: SlidersHorizontal,
    terms:
      "профиль имя приложение автозапуск при входе обновления быстрый старт логи",
  },
  {
    name: "Подключения",
    icon: Cable,
    terms:
      "календарь подписки исключения ics ai ии чат анализ модель провайдер openai облако синхронизация",
  },
  {
    name: "Запись и MCP",
    icon: Mic,
    terms:
      "микрофон звук проверка звонки автозапись горячие клавиши сочетания агенты skill asr распознавание",
  },
  {
    name: "Диктовка и импорт",
    icon: AudioLines,
    terms:
      "голосовой ввод сочетание клавиш сниппеты подстановки история папка автоимпорт watch folder",
  },
  {
    name: "Шаблоны",
    icon: FileText,
    terms: "конспект инструкция дубликат шаблоны встреч",
  },
  {
    name: "Словарь",
    icon: BookOpen,
    terms: "термины произношение числа даты itn замены транскрипт",
  },
  {
    name: "Хранилище и приватность",
    icon: Shield,
    terms: "хранение удаление аудио данные безопасность доступ",
  },
];

export function Settings({
  start,
  saved,
  appInfo,
  checkingUpdates,
  onCheckUpdates,
  onToggleAutostart,
}: {
  start: () => void;
  saved: string;
  appInfo?: AppInfo;
  checkingUpdates?: boolean;
  onCheckUpdates?: () => void;
  onToggleAutostart?: (enabled: boolean) => void;
}) {
  const workspace = useWorkspace();
  const { api, library, settings, policy, setRetentionDays, notify, error } =
    workspace;
  const [replaying, setReplaying] = useState(false);
  async function replay() {
    setReplaying(true);
    try {
      await applyVocabulary(workspace);
    } catch {
      // The workspace reports failed saves and replay errors.
    } finally {
      setReplaying(false);
    }
  }
  const p = library.preferences;
  const [group, set] = useState("Основные");
  const [query, search] = useState("");
  const results = categories.filter(({ name, terms }) =>
    (name + " " + terms).toLowerCase().includes(query.trim().toLowerCase()),
  );
  const section = useRef<HTMLElement>(null);
  const [view, browse] = useState(p.provider);
  const [ignoreInput, setIgnoreInput] = useState("");
  const [scenarios, setScenarios] = useState<LlmScenarios>({
    summary: { provider: "", model: "" },
    chat: { provider: "", model: "" },
    analysis: { provider: "", model: "" },
  });
  useEffect(() => {
    let cancelled = false;
    api
      .llmScenarios?.()
      .then((loaded) => {
        if (!cancelled) setScenarios(loaded);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [api]);
  function updateScenario(
    key: keyof LlmScenarios,
    patch: Partial<LlmScenarios["summary"]>,
  ) {
    const next: LlmScenarios = {
      ...scenarios,
      [key]: { ...scenarios[key], ...patch },
    };
    setScenarios(next);
    api
      .saveLlmScenarios?.(next)
      .then(() => notify("Сценарий AI сохранён"))
      .catch(error);
  }
  const availableProviders = (library.providers ?? providers).filter(
    (item) => item !== "По умолчанию",
  );
  const ignoredRules = p.calendarIgnored ?? [];
  function addIgnoreRule() {
    const trimmed = ignoreInput.trim();
    if (!trimmed) return;
    settings({ calendarIgnored: [...ignoredRules, trimmed] });
    setIgnoreInput("");
  }
  function removeIgnoreRule(rule: string) {
    settings({
      calendarIgnored: ignoredRules.filter((item) => item !== rule),
    });
  }
  const privacy = library.privacy ?? [
    "На этом устройстве",
    "Локально",
    p.provider,
    "Отключена",
    "По запросу",
  ];
  return (
    <section className="column settings studio" ref={section}>
      <div className="line">
        <h1 className="grow">Настройки</h1>
        {group !== "Шаблоны" && group !== "Диктовка и импорт" && (
          <small role="status">{saved}</small>
        )}
      </div>

      <div className="studio-layout">
        <div className="studio-nav" role="group" aria-label="Разделы настроек">
          <label className="studio-search">
            <Search />
            <input
              type="search"
              aria-label="Поиск настроек"
              placeholder="Поиск настроек"
              value={query}
              onChange={(e) => search(e.target.value)}
            />
          </label>
          {results.map(({ name, icon: Icon }) => (
            <button
              key={name}
              aria-pressed={name === group}
              onClick={() => {
                section.current?.scrollIntoView({ block: "start" });
                set(name);
                search("");
              }}
            >
              <Icon />
              {name}
            </button>
          ))}
          {!results.length && (
            <small role="status">Нет подходящих разделов</small>
          )}
        </div>
        <div className="studio-content">
          {group === "Шаблоны" ? (
            <TemplateStudio />
          ) : group === "Диктовка и импорт" ? (
            <CaptureSettings />
          ) : group === "Словарь" ? (
            <>
              <Vocabulary />
              <SettingsCard title="Замены в транскрипте">
                <div className="vocabulary-guide">
                  <code>{"Deckhouse <= [декхаус*, дэкхаус*]"}</code>
                  <p>
                    Звёздочка в конце заменяет любое окончание. Например,
                    «декхаусом» и «дэкхауса» станут Deckhouse.
                  </p>
                  <p>
                    Вводите варианты произношения по одному. Термин на латинице
                    без вариантов служит только подсказкой при распознавании
                    речи.
                  </p>
                </div>
                <div className="vocabulary-replay">
                  <small>
                    Сохранённые правила обновят транскрипты без повторного
                    распознавания аудио. Ручные правки сохранятся.
                  </small>
                  <button
                    className="outline"
                    disabled={replaying || !!workspace.recording}
                    aria-busy={replaying}
                    onClick={replay}
                  >
                    <BookOpen />
                    {replaying
                      ? "Применяю словарь…"
                      : "Применить ко всем встречам"}
                  </button>
                  {workspace.recording && (
                    <small>Дождитесь окончания записи.</small>
                  )}
                </div>
              </SettingsCard>
            </>
          ) : group === "Запись и MCP" ? (
            <>
              <AudioCheckCard settings />
              <DesktopSettings />
            </>
          ) : group === "Основные" ? (
            <>
              <SettingsCard
                title="Профиль"
                description="Имя для ваших реплик в транскрипте."
              >
                <label className="item">
                  Ваше имя
                  <input
                    value={p.name}
                    onChange={(e) => settings({ name: e.target.value })}
                  />
                </label>
                {appInfo?.can_autostart && onToggleAutostart && (
                  <label className="item">
                    <input
                      checked={appInfo.autostart}
                      onChange={(e) => onToggleAutostart(e.target.checked)}
                      type="checkbox"
                    />
                    Запускать при входе в систему
                  </label>
                )}
              </SettingsCard>
              <SettingsCard
                title="Приложение"
                description={
                  appInfo?.version
                    ? "Версия notetaker " + appInfo.version
                    : undefined
                }
              >
                <div className="line wrap">
                  <button className="outline" onClick={start}>
                    Быстрый старт
                  </button>
                  {onCheckUpdates && (
                    <Guard
                      fields={["check_updates"]}
                      locked={policy?.disable_auto_updates}
                    >
                      <button
                        className="outline"
                        disabled={checkingUpdates}
                        onClick={onCheckUpdates}
                      >
                        {checkingUpdates ? "Проверяю…" : "Проверить обновления"}
                      </button>
                    </Guard>
                  )}
                  {api.openLogs && (
                    <button
                      className="outline"
                      onClick={() => void api.openLogs?.().catch(error)}
                    >
                      Открыть папку логов
                    </button>
                  )}
                </div>
              </SettingsCard>
            </>
          ) : group === "Подключения" ? (
            <>
              <SettingsCard
                title="Встречи из календаря"
                description="Подключите календарь, чтобы видеть ближайшие звонки."
              >
                <label className="item">
                  <input
                    checked={p.calendar}
                    onChange={() => settings({ calendar: !p.calendar })}
                    type="checkbox"
                  />
                  Календарь
                </label>
                <Feeds />
                <div className="calendar-ignore">
                  <div className="line">
                    <strong>Не записывать из календаря</strong>
                  </div>
                  <p className="muted">
                    События, в названии которых есть правило, скрываются из
                    ближайших встреч и не привязываются к записям.
                  </p>
                  <form
                    className="line"
                    onSubmit={(e) => {
                      e.preventDefault();
                      addIgnoreRule();
                    }}
                  >
                    <input
                      className="grow"
                      aria-label="Исключить встречу из календаря"
                      placeholder="Например: Duty или Обед"
                      value={ignoreInput}
                      onChange={(e) => setIgnoreInput(e.target.value)}
                    />
                    <button disabled={!ignoreInput.trim()}>Добавить</button>
                  </form>
                  {ignoredRules.length > 0 && (
                    <div className="line wrap ignore-tags">
                      {ignoredRules.map((rule) => (
                        <span key={rule} className="tag ignore-tag">
                          <span>{rule}</span>
                          <button
                            type="button"
                            className="chip-remove"
                            aria-label={`Удалить исключение «${rule}»`}
                            onClick={() => removeIgnoreRule(rule)}
                          >
                            <X />
                          </button>
                        </span>
                      ))}
                    </div>
                  )}
                </div>
              </SettingsCard>
              <SettingsCard
                title="Источник ответов AI"
                description={"Активен · " + p.provider}
              >
                <Guard
                  fields={["mode", "llm_provider", "llm_url"]}
                  locked={policy?.force_local_mode}
                >
                  <div className="item wrap">
                    <span className="grow">Провайдер AI</span>
                    <Choices
                      label="Провайдер AI"
                      options={library.providers ?? providers}
                      value={view}
                      change={browse}
                    />
                    <button
                      className="primary"
                      disabled={view === p.provider}
                      onClick={() => settings({ provider: view })}
                    >
                      Активировать
                    </button>
                  </div>

                  {view !== p.provider && (
                    <p className="muted">
                      Просмотр настроек не меняет провайдера.
                    </p>
                  )}
                  <details className="advanced">
                    <summary>Модели по сценариям</summary>
                    <p className="muted">
                      Можно назначить отдельную нейросеть для глубокого анализа
                      встреч и вопросов из чата.
                    </p>
                    {(
                      [
                        ["summary", "Конспект"],
                        ["chat", "Чат и вопросы"],
                        ["analysis", "Анализ (другая нейронка)"],
                      ] as const
                    ).map(([key, label]) => (
                      <div key={key} className="item wrap">
                        <span className="grow">{label}</span>
                        <select
                          aria-label={`Провайдер для сценария «${label}»`}
                          value={scenarios[key].provider}
                          onChange={(e) =>
                            updateScenario(key, { provider: e.target.value })
                          }
                        >
                          <option value="">По умолчанию</option>
                          {availableProviders.map((prov) => (
                            <option key={prov} value={prov}>
                              {prov}
                            </option>
                          ))}
                        </select>
                        <input
                          aria-label={`Модель для сценария «${label}»`}
                          placeholder="Модель (опционально)"
                          value={scenarios[key].model}
                          onChange={(e) =>
                            updateScenario(key, { model: e.target.value })
                          }
                        />
                      </div>
                    ))}
                  </details>
                </Guard>
              </SettingsCard>
              <Guard
                fields={["cloud_sync"]}
                locked={policy?.disable_cloud_sync}
              >
                <CloudSyncSettings />
              </Guard>
            </>
          ) : (
            <SettingsCard
              title="Хранилище"
              description="Оригиналы заметок и конспектов хранятся в библиотеке в формате Markdown."
            >
              <Guard fields={["retention_days"]}>
                <div className="item wrap">
                  <span className="grow">Хранение аудиозаписей</span>
                  <select
                    aria-label="Хранение аудиозаписей"
                    value={
                      p.retentionDays === null
                        ? "forever"
                        : String(p.retentionDays ?? 7)
                    }
                    onChange={(e) => {
                      const v = e.target.value;
                      setRetentionDays(v === "forever" ? null : Number(v));
                    }}
                  >
                    <option value="0">Сразу удалять после обработки</option>
                    <option value="7">7 дней</option>
                    <option value="30">30 дней</option>
                    {typeof p.retentionDays === "number" &&
                      ![0, 7, 30].includes(p.retentionDays) && (
                        <option value={String(p.retentionDays)}>
                          {p.retentionDays} дн.
                        </option>
                      )}
                    <option value="forever">Хранить всегда</option>
                  </select>
                </div>
              </Guard>
            </SettingsCard>
          )}
          {(group === "Основные" || group === "Хранилище и приватность") && (
            <SettingsCard title="Как обрабатываются данные">
              {[
                "Аудио",
                "Распознавание",
                "AI-конспект",
                "Синхронизация",
                "Доступ к Толку",
              ].map((s, i) => (
                <div key={s} className="item">
                  <span className="grow">{s}</span>
                  <small>{privacy[i]}</small>
                </div>
              ))}
            </SettingsCard>
          )}
        </div>
      </div>
    </section>
  );
}

export function Onboarding({ close }: { close: () => void }) {
  const { library, settings, showExample } = useWorkspace();
  return (
    <Modal title="Быстрый старт" close={close}>
      <div className="onboarding">
        <AudioCheckCard />
        <label className="settings-card name-card">
          <strong>Ваше имя</strong>
          <input
            value={library.preferences.name}
            onChange={(e) => settings({ name: e.target.value })}
          />
        </label>
        <SettingsCard title="Готовность и модели">
          <Readiness />
        </SettingsCard>
      </div>
      <div className="dialog-actions line wrap">
        <button
          onClick={() => {
            close();
            showExample();
          }}
        >
          Посмотреть пример встречи
        </button>
        <button className="primary" onClick={close}>
          Начать
        </button>
      </div>
    </Modal>
  );
}
