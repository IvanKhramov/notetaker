import { useEffect, useState, type ReactNode } from "react";
import { useWorkspace } from "../context";
import { PolicyBadge } from "./Preflight";
import { Copy, FolderOpen, Plus, Trash2, Undo2 } from "lucide-react";
import { Choices, SettingsCard } from "./Common";
import {
  isPreview,
  studio,
  studioError,
  type InboxConfig,
  type DictationConfig,
} from "../api/studio";
import type { Feed, Hotkeys, Preset, Remote } from "../api/desktop";
import {
  browserBridgeStatus,
  extractBrowserExtension,
  installBrowserBridge,
  openBrowserExtensionDir,
  saveBrowserExtensionZip,
  type BridgeBrowser,
} from "../api/meetlog";

export function Guard({
  fields,
  locked,
  children,
}: {
  fields: string[];
  locked?: boolean;
  children: ReactNode;
}) {
  const { policy } = useWorkspace();
  const disabled =
    locked || fields.some((f) => policy?.locked_fields.includes(f));
  return (
    <fieldset className="settings-lock" disabled={disabled}>
      {disabled && <PolicyBadge />}
      {children}
    </fieldset>
  );
}
export function Feeds() {
  const { api, error, settings, refreshCalendar, library } = useWorkspace();
  const [feeds, set] = useState<Feed[]>([]),
    [name, title] = useState(""),
    [url, link] = useState(""),
    [tested, test] = useState(""),
    [busy, lock] = useState(false);
  useEffect(() => {
    api.feeds().then(set).catch(error);
  }, [api]);
  async function run(action: () => Promise<void>) {
    lock(true);
    try {
      await action();
    } catch (e) {
      error(e);
    } finally {
      lock(false);
    }
  }
  async function reload() {
    set(await api.feeds());
    if (library.preferences.calendar) refreshCalendar?.();
  }
  return (
    <Guard fields={["calendars"]}>
      <fieldset className="feed-settings" disabled={busy}>
        <strong>Подписки ICS</strong>
        {feeds.map((f) => (
          <div key={f.id} className="line">
            <span className="grow">{f.name}</span>
            <button
              onClick={() =>
                run(async () => {
                  await api.removeFeed(f.id);
                  await reload();
                })
              }
            >
              Удалить
            </button>
          </div>
        ))}
        <div className="line wrap">
          <input
            placeholder="Название календаря"
            aria-label="Название календаря"
            value={name}
            onChange={(e) => title(e.target.value)}
          />
          <input
            placeholder="Ссылка ICS"
            aria-label="Ссылка ICS"
            type="password"
            autoComplete="off"
            value={url}
            onChange={(e) => {
              link(e.target.value.trim());
              test("");
            }}
          />
          <button
            disabled={!url}
            onClick={() =>
              run(async () => {
                test("");
                const result = await api.testFeed(url);
                if (result?.ok === false)
                  throw Error(result.error || "Календарь недоступен");
                test(url);
              })
            }
          >
            Проверить
          </button>
          {tested && <small>Проверено</small>}
          <button
            disabled={!name.trim() || !url || tested !== url}
            onClick={() =>
              run(async () => {
                await api.addFeed(name.trim(), url);
                title("");
                link("");
                test("");
                if (!library.preferences.calendar) settings({ calendar: true });
                await reload();
              })
            }
          >
            Добавить календарь
          </button>
        </div>
      </fieldset>
    </Guard>
  );
}
export function Vocabulary() {
  const { api, error, library, notify, settings } = useWorkspace();
  const [items, set] = useState<Preset[]>([]),
    [itn, toggle] = useState(!!library.preferences.enableItn),
    [term, word] = useState(""),
    [alias, variant] = useState("");
  useEffect(() => {
    api.presets().then(set).catch(error);
  }, [api]);
  return (
    <Guard fields={["vocabulary_presets", "enable_itn"]}>
      <SettingsCard
        title="Словарь"
        description="Выберите наборы терминов для распознавания речи."
      >
        {items.map((p) => (
          <label className="item" key={p.id}>
            <input
              type="checkbox"
              checked={!!p.enabled}
              onChange={() =>
                set(
                  items.map((i) =>
                    i === p ? { ...i, enabled: !i.enabled } : i,
                  ),
                )
              }
            />
            {p.name}
          </label>
        ))}
        <label className="item">
          <input type="checkbox" checked={itn} onChange={() => toggle(!itn)} />{" "}
          ITN · Преобразовывать числа и даты
        </label>
        <button
          className="outline save"
          onClick={() =>
            api
              .saveVocabulary(
                items.filter((i) => i.enabled).map((i) => i.id),
                itn,
              )
              .then(() => {
                settings({ enableItn: itn });
                notify("Словарь сохранён");
              })
              .catch(error)
          }
        >
          Сохранить словарь
        </button>
      </SettingsCard>
      <SettingsCard
        title="Свои термины"
        description="Добавьте имя или название и укажите, как оно звучит."
      >
        <div className="line wrap">
          <input
            className="grow"
            aria-label="Термин"
            placeholder="Термин"
            value={term}
            onChange={(e) => word(e.target.value)}
          />
          <input
            className="grow"
            aria-label="Вариант произношения"
            placeholder="Вариант произношения"
            value={alias}
            onChange={(e) => variant(e.target.value)}
          />
          <button
            disabled={!term.trim()}
            onClick={() =>
              api
                .addTerm(term.trim(), alias.trim() || undefined)
                .then(() => {
                  word("");
                  variant("");
                  notify("Термин добавлен");
                })
                .catch(error)
            }
          >
            Добавить в словарь
          </button>
        </div>
      </SettingsCard>
    </Guard>
  );
}
export function DesktopSettings() {
  const { api, library, saveCalls, notify, error, copy, policy } =
    useWorkspace();
  const p = library.preferences;
  const [keys, setKeys] = useState<Hotkeys>(),
    [app, edit] = useState(""),
    [client, choose] = useState("claude"),
    [scope, folder] = useState("");
  const [remote, configure] = useState<Remote>(),
    [key, secret] = useState("");
  useEffect(() => {
    api
      .remote()
      .then((c) =>
        configure({
          ...c,
          provider: c.provider || "openai",
          model: c.model || "whisper-1",
          language: c.language || "ru",
        }),
      )
      .catch(error);
  }, [api]);
  const apps = p.autoRecordApps ?? [];
  useEffect(() => {
    api.hotkeys().then(setKeys).catch(error);
  }, [api]);
  return (
    <>
      <Guard fields={["detect_calls", "auto_record_apps"]}>
        <SettingsCard
          title="Обнаружение звонков"
          description="Автозапись только для выбранных приложений"
        >
          <label className="item">
            <input
              type="checkbox"
              checked={!!p.detectCalls}
              onChange={(e) => saveCalls(e.target.checked, apps).catch(error)}
            />{" "}
            Обнаруживать звонки
          </label>
          {apps.length > 0 && (
            <div className="line wrap">
              {apps.map((a) => (
                <button
                  key={a}
                  className="app-chip"
                  title={"Убрать из автозаписи · " + a}
                  onClick={() =>
                    saveCalls(
                      !!p.detectCalls,
                      apps.filter((x) => x !== a),
                    ).catch(error)
                  }
                >
                  {a} ×
                </button>
              ))}
            </div>
          )}
          <div className="line wrap">
            <input
              className="grow"
              aria-label="Приложение"
              placeholder="Например, Zoom"
              value={app}
              onChange={(e) => edit(e.target.value)}
            />
            <button
              className="outline"
              disabled={!app.trim()}
              onClick={() =>
                saveCalls(true, [...new Set([...apps, app.trim()])])
                  .then(() => edit(""))
                  .catch(error)
              }
            >
              Всегда записывать
            </button>
          </div>
        </SettingsCard>
      </Guard>
      <Guard fields={["hotkey", "recap_hotkey", "bookmark_hotkey"]}>
        <SettingsCard
          title="Глобальные сочетания клавиш"
          description="Эти команды работают и в других приложениях."
        >
          {keys?.error && <p role="alert">{keys.error}</p>}
          {keys && (
            <>
              {(["hotkey", "recap_hotkey", "bookmark_hotkey"] as const).map(
                (k, i) => (
                  <label className="item shortcut" key={k}>
                    {["Запись", "Конспект", "Закладка"][i]}
                    <input
                      value={keys[k] ?? ""}
                      onChange={(e) =>
                        setKeys({ ...keys, [k]: e.target.value })
                      }
                    />
                  </label>
                ),
              )}
              <button
                className="outline save"
                onClick={() =>
                  api
                    .saveHotkeys(keys)
                    .then(() => api.hotkeys())
                    .then((updated) => {
                      setKeys(updated);
                      notify("Сочетания сохранены");
                    })
                    .catch(error)
                }
              >
                Сохранить сочетания
              </button>
            </>
          )}
        </SettingsCard>
      </Guard>
      <SettingsCard
        title="Подключение AI-агентов (MCP и SKILL.md)"
        description="Выберите клиент и папку, затем скопируйте настройки."
      >
        <div className="agent-settings">
          <label>
            Клиент
            <select
              aria-label="Клиент MCP"
              value={client}
              onChange={(e) => choose(e.target.value)}
            >
              <option value="claude">Claude Code</option>
              <option value="codex">Codex</option>
              <option value="cursor">Cursor</option>
            </select>
          </label>
          <label>
            Область доступа
            <Choices
              label="Область MCP"
              options={["", ...library.folders]}
              value={scope}
              change={folder}
            />
          </label>
          <button
            className="outline"
            onClick={() =>
              api
                .mcp(client, scope || undefined)
                .then((v) => copy(v.snippet))
                .catch(error)
            }
          >
            <Copy />
            Копировать конфигурацию MCP
          </button>
          <button
            className="outline"
            onClick={() =>
              api
                .mcp(client, scope || undefined)
                .then((v) => copy(v.skill_install))
                .catch(error)
            }
          >
            <Copy />
            Копировать команду SKILL.md
          </button>
        </div>
      </SettingsCard>
      {remote && (
        <Guard
          fields={["asr_mode", "asr_url"]}
          locked={policy?.force_local_mode}
        >
          <section className="settings-card">
            <label className="item">
              <input
                type="checkbox"
                checked={remote.enabled}
                onChange={() =>
                  configure({ ...remote, enabled: !remote.enabled })
                }
              />{" "}
              <strong>Удалённое распознавание (Remote ASR)</strong>
            </label>
            <small>В Hybrid аудио отправляется на указанный сервер.</small>
            {remote.enabled && (
              <>
                <label className="item">
                  Провайдер ASR
                  <Choices
                    label="Провайдер ASR"
                    options={["openai", "speechkit"]}
                    value={remote.provider}
                    change={(provider) => {
                      secret("");
                      configure({ ...remote, provider, base_url: "" });
                    }}
                  />
                </label>
                {(["base_url", "model", "language", "folder_id"] as const).map(
                  (k, i) => (
                    <label key={k} className="item">
                      {["Сервер ASR", "Модель", "Язык", "Каталог SpeechKit"][i]}
                      <input
                        value={remote[k] ?? ""}
                        onChange={(e) =>
                          configure({ ...remote, [k]: e.target.value })
                        }
                      />
                    </label>
                  ),
                )}
                <label className="item">
                  Ключ ASR
                  <input
                    type="password"
                    autoComplete="off"
                    aria-label="Ключ ASR"
                    placeholder="Ключ ASR"
                    value={key}
                    onChange={(e) => secret(e.target.value)}
                  />
                </label>
              </>
            )}
            <button
              className="outline save"
              disabled={remote.enabled && !remote.base_url.trim()}
              onClick={() =>
                api
                  .saveRemote(remote, key || undefined)
                  .then(() => {
                    secret("");
                    notify("Настройки ASR сохранены");
                  })
                  .catch(error)
              }
            >
              Сохранить ASR
            </button>
          </section>
        </Guard>
      )}
    </>
  );
}

// Schedule the next read only after the last one finishes. Refreshing after a
// write invalidates any in-flight read without discarding an unsaved draft.
function useLiveStatus<T>(read: () => Promise<T>) {
  const [value, setValue] = useState<T>();
  const [failure, fail] = useState("");
  const [revision, refresh] = useState(0);
  useEffect(() => {
    let active = true;
    let timer: number;
    async function poll() {
      try {
        const status = await read();
        if (active) {
          setValue(status);
          fail("");
        }
      } catch (e) {
        if (active) fail(studioError(e));
      } finally {
        if (active) timer = window.setTimeout(poll, 5000);
      }
    }
    void poll();
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [read, revision]);
  function reload(latest?: T) {
    if (latest !== undefined) setValue(latest);
    refresh((n) => n + 1);
  }
  return { value, failure, reload };
}

export function CaptureSettings() {
  return (
    <>
      {isPreview() && (
        <small>Деморежим. Файлы и буфер обмена не изменяются.</small>
      )}
      <Guard
        fields={["dictation_enabled", "dictation_hotkey", "dictation_snippets"]}
      >
        <DictationSettings />
      </Guard>
      <Guard fields={["watch_inbox"]}>
        <InboxSettings />
      </Guard>
      <BrowserBridgeSettings />
    </>
  );
}

function BrowserBridgeSettings() {
  const { notify } = useWorkspace();
  const { value, failure, reload } = useLiveStatus(browserBridgeStatus);
  const [id, setId] = useState("");
  const [browser, setBrowser] = useState<BridgeBrowser>("all");
  const [busy, setBusy] = useState(false);
  const [extBusy, setExtBusy] = useState<"extract" | "open" | "zip" | null>(
    null,
  );
  const [savedZip, setSavedZip] = useState("");
  const [extractedPath, setExtractedPath] = useState("");
  const [error, setError] = useState("");
  const valid = /^[a-p]{32}$/.test(id);
  const invalid = !!id && !valid;
  const extensionDir = extractedPath || value?.extension_dir || "";
  const extracted = !!extractedPath || !!value?.extension_extracted;
  const upToDate =
    !!extractedPath || (extracted && value?.extension_up_to_date !== false);
  const versionLabel = value?.bundled_version
    ? `v${value.bundled_version}`
    : "";

  async function downloadExtension() {
    if (!value || extBusy) return;
    setExtBusy("extract");
    setError("");
    try {
      const result = await extractBrowserExtension(true);
      if (result) {
        setExtractedPath(result.path);
        reload();
        notify(
          result.revealed
            ? `Расширение v${result.version} сохранено и открыто в проводнике`
            : `Расширение v${result.version} сохранено в папку`,
        );
      }
    } catch (e) {
      setError("Не удалось сохранить расширение. " + studioError(e));
    } finally {
      setExtBusy(null);
    }
  }

  async function openExtensionFolder() {
    if (!value || extBusy) return;
    setExtBusy("open");
    setError("");
    try {
      const result = await openBrowserExtensionDir();
      if (result?.path) {
        setExtractedPath(result.path);
        reload();
      }
    } catch (e) {
      setError("Не удалось открыть папку расширения. " + studioError(e));
    } finally {
      setExtBusy(null);
    }
  }

  async function downloadExtensionZip() {
    if (!value || extBusy) return;
    setExtBusy("zip");
    setError("");
    try {
      const result = await saveBrowserExtensionZip();
      if (result) {
        setSavedZip(result.path);
        notify(`ZIP расширения сохранён в Загрузки`);
      }
    } catch (e) {
      setError("Не удалось сохранить ZIP-архив. " + studioError(e));
    } finally {
      setExtBusy(null);
    }
  }

  async function copyExtensionPath() {
    if (!extensionDir) return;
    try {
      await navigator.clipboard.writeText(extensionDir);
      notify("Путь к папке расширения скопирован");
    } catch {
      notify("Не удалось скопировать путь");
    }
  }

  async function install() {
    if (!value || !valid || busy) return;
    setBusy(true);
    setError("");
    try {
      const result = await installBrowserBridge(id, browser);
      if (result?.installed) {
        reload();
        notify("Расширение подключено");
      }
    } catch (e) {
      setError("Не удалось подключить расширение. " + studioError(e));
      reload();
    } finally {
      setBusy(false);
    }
  }

  return (
    <SettingsCard
      title="Расширение браузера (Chrome / Edge)"
      description="Передавайте записи встреч из вкладки браузера в локальную библиотеку."
    >
      <div className="line wrap" role="status">
        {failure ? (
          <small>Не удалось проверить подключение. {failure}</small>
        ) : value === null ? (
          <small>Подключение доступно в настольном приложении.</small>
        ) : value ? (
          <>
            <span className={value.installed ? "tag studio-accent" : "tag"}>
              {value.installed ? "Подключено" : "Не настроено"}
            </span>
            {extracted && (
              <span className={upToDate ? "tag" : "tag bridge-pending"}>
                {upToDate
                  ? `Файлы готовы${versionLabel ? ` · ${versionLabel}` : ""}`
                  : `Доступно обновление${versionLabel ? ` · ${versionLabel}` : ""}`}
              </span>
            )}
            <small>Манифестов · {value.manifests.length}</small>
            {value.active_recordings > 0 && (
              <span className="tag">
                Активных записей · {value.active_recordings}
              </span>
            )}
            {value.pending_packets > 0 && (
              <span className="tag bridge-pending">
                Пакетов в очереди · {value.pending_packets}
              </span>
            )}
          </>
        ) : (
          <small>Проверяем подключение…</small>
        )}
      </div>

      <div className="bridge-download">
        <div className="line wrap">
          <button
            className={!extracted || !upToDate ? "primary" : "ghost"}
            disabled={!value || !!failure || extBusy !== null}
            onClick={downloadExtension}
          >
            {extBusy === "extract"
              ? "Сохраняем расширение…"
              : !extracted
                ? `Скачать расширение${versionLabel ? ` (${versionLabel})` : ""}`
                : !upToDate
                  ? `Обновить расширение (${versionLabel})`
                  : "Обновить файлы"}
          </button>
          {extracted && (
            <button
              className="ghost"
              disabled={!value || !!failure || extBusy !== null}
              onClick={openExtensionFolder}
            >
              {extBusy === "open" ? "Открываем…" : "Открыть папку"}
            </button>
          )}
          <button
            className="ghost"
            disabled={!value || !!failure || extBusy !== null}
            onClick={downloadExtensionZip}
          >
            {extBusy === "zip" ? "Создаём ZIP…" : "Скачать ZIP"}
          </button>
        </div>
        {extracted && extensionDir && (
          <div className="bridge-path-row">
            <code className="bridge-path" title={extensionDir}>
              {extensionDir}
            </code>
            <button type="button" className="ghost" onClick={copyExtensionPath}>
              Скопировать путь
            </button>
          </div>
        )}
        {savedZip && (
          <small className="bridge-zip-note">
            Архив сохранён: <code>{savedZip}</code>
          </small>
        )}
      </div>

      <ol className="bridge-steps">
        <li>
          Нажмите «Скачать расширение» — Notetaker распакует готовую папку
          локально и откроет её в проводнике.
        </li>
        <li>
          Откройте <code>chrome://extensions</code> или{" "}
          <code>edge://extensions</code>, включите режим разработчика и нажмите
          «Загрузить распакованное расширение», выбрав эту папку.
        </li>
        <li>
          Скопируйте ID расширения из браузера, вставьте ниже и нажмите
          «Подключить расширение».
        </li>
      </ol>
      <fieldset className="settings-lock" disabled={busy}>
        <div className="bridge-fields">
          <label>
            ID расширения
            <input
              value={id}
              autoCapitalize="none"
              spellCheck={false}
              aria-invalid={invalid}
              aria-describedby="bridge-id-hint"
              placeholder="Вставьте ID из браузера"
              onChange={(e) => {
                setId(e.target.value);
                setError("");
              }}
            />
          </label>
          <label>
            Браузер
            <select
              value={browser}
              onChange={(e) => {
                setBrowser(e.target.value as BridgeBrowser);
                setError("");
              }}
            >
              <option value="all">Chrome и Edge (все)</option>
              <option value="chrome">Chrome</option>
              <option value="edge">Edge</option>
              <option value="chromium">Chromium</option>
            </select>
          </label>
        </div>
        <small id="bridge-id-hint" role={invalid ? "alert" : undefined}>
          {invalid && "Проверьте ID. "}Нужны 32 строчные латинские буквы от a до
          p.
        </small>
        {error && <small role="alert">{error}</small>}
        <button
          className="primary save"
          disabled={!valid || !value || !!failure}
          onClick={install}
        >
          {busy ? "Подключаем…" : "Подключить расширение"}
        </button>
      </fieldset>
    </SettingsCard>
  );
}

function DictationSettings() {
  const { api, library, settings, notify, error } = useWorkspace();
  const p = library.preferences;
  const [draft, edit] = useState<Partial<DictationConfig>>({});
  const [busy, lock] = useState(false);
  const status = useLiveStatus(studio.dictation);
  const history = useLiveStatus(studio.history);
  const { enabled, hotkey, snippets, auto_paste, show_indicator } = {
    enabled: !!p.dictationEnabled,
    hotkey: p.dictationHotkey ?? "",
    auto_paste: false,
    show_indicator: false,
    ...status.value,
    ...draft,
  };
  const active = !!status.value && status.value.phase !== "idle";
  const phase = status.value?.phase;
  const state =
    phase === "listening"
      ? "Слушаю"
      : phase === "transcribing"
        ? "Распознаю"
        : phase === "starting"
          ? "Запуск"
          : phase === "cancelling"
            ? "Отмена"
            : (status.value?.enabled ?? p.dictationEnabled)
              ? "Включена"
              : "Выключена";
  const patch = (change: Partial<DictationConfig>) =>
    edit({ ...draft, ...change });
  const triggers = snippets?.map((s) => s.trigger.trim().toLowerCase()) ?? [];
  const invalid = snippets?.some(
    (s, i) =>
      !triggers[i] || !s.text.trim() || triggers.indexOf(triggers[i]) !== i,
  );

  async function save() {
    lock(true);
    try {
      if (snippets) {
        await studio.saveDictation({
          enabled,
          hotkey,
          auto_paste,
          show_indicator,
          snippets: snippets.map((s) => ({
            trigger: s.trigger.trim(),
            text: s.text,
          })),
        });
      }
      if (!snippets || isPreview()) await api.saveDictation(enabled, hotkey);
      settings({ dictationEnabled: enabled, dictationHotkey: hotkey });
      if (status.value && snippets) {
        status.reload({
          ...status.value,
          enabled,
          hotkey,
          snippets,
          auto_paste,
          show_indicator,
        });
        edit({});
      }
      notify("Диктовка сохранена");
    } catch (e) {
      error(e);
    } finally {
      lock(false);
    }
  }

  return (
    <SettingsCard
      title="Голосовой ввод (диктовка)"
      description="Сочетание клавиш запускает голосовой ввод из других приложений."
    >
      <fieldset className="settings-lock" disabled={busy}>
        <label className="item">
          <input
            type="checkbox"
            checked={enabled}
            onChange={() => patch({ enabled: !enabled })}
          />
          Диктовка
          <span aria-hidden="true" className="tag">
            {state}
          </span>
        </label>
        {enabled && (
          <label className="item shortcut">
            Сочетание клавиш
            <input
              aria-label="Сочетание для диктовки"
              placeholder="Ctrl+Shift+D"
              value={hotkey}
              onChange={(e) => patch({ hotkey: e.target.value })}
            />
          </label>
        )}
        {(status.failure || status.value?.last_error) && (
          <small role="alert">
            {status.failure || status.value?.last_error}
          </small>
        )}
        {snippets && (
          <>
            <label className="item">
              <input
                type="checkbox"
                checked={!!show_indicator}
                onChange={() => patch({ show_indicator: !show_indicator })}
              />
              Показывать индикатор диктовки
            </label>
            <label className="item">
              <input
                type="checkbox"
                checked={!!auto_paste}
                onChange={() => patch({ auto_paste: !auto_paste })}
              />
              Вставлять текст в активное окно
            </label>
            <strong>Голосовые подстановки</strong>
            {snippets.map((s, i) => (
              <div className="snippet-row" key={i}>
                <input
                  aria-label={"Фраза " + (i + 1)}
                  placeholder="Когда говорю…"
                  value={s.trigger}
                  onChange={(e) =>
                    patch({
                      snippets: snippets.map((row, j) =>
                        i === j ? { ...row, trigger: e.target.value } : row,
                      ),
                    })
                  }
                />
                <textarea
                  aria-label={"Подстановка " + (i + 1)}
                  placeholder="Вставить текст…"
                  rows={1}
                  value={s.text}
                  onChange={(e) =>
                    patch({
                      snippets: snippets.map((row, j) =>
                        i === j ? { ...row, text: e.target.value } : row,
                      ),
                    })
                  }
                />
                <button
                  aria-label={"Удалить подстановку " + (i + 1)}
                  onClick={() =>
                    patch({ snippets: snippets.filter((_, j) => i !== j) })
                  }
                >
                  <Trash2 />
                </button>
              </div>
            ))}
            {invalid && (
              <small role="alert">
                Укажите уникальные фразы и текст подстановки.
              </small>
            )}
          </>
        )}
        <div className="line wrap">
          {snippets && (
            <button
              onClick={() =>
                patch({ snippets: [...snippets, { trigger: "", text: "" }] })
              }
            >
              <Plus />
              Добавить подстановку
            </button>
          )}
          <button
            className="outline"
            disabled={active || invalid || (enabled && !hotkey.trim())}
            onClick={save}
          >
            Сохранить диктовку
          </button>
        </div>
        <div className="line wrap studio-divider">
          <strong className="grow">Недавние диктовки</strong>
          {!!history.value?.length && (
            <button
              title="Удалить последнюю фразу из истории. Вставленный текст останется в приложении."
              disabled={!!history.failure || active}
              onClick={async () => {
                lock(true);
                try {
                  await studio.undo();
                  history.reload(history.value?.slice(1));
                  notify("Последняя диктовка удалена из истории");
                } catch (e) {
                  error(e);
                } finally {
                  lock(false);
                }
              }}
            >
              <Undo2 />
              Отменить последнюю
            </button>
          )}
        </div>
        {history.failure ? (
          <small role="alert">История недоступна. {history.failure}</small>
        ) : history.value?.length === 0 ? (
          <small>Здесь появятся последние фразы.</small>
        ) : (
          history.value?.slice(0, 5).map((entry, i) => (
            <div key={i} className="line">
              <small>
                {new Date(entry.timestamp).toLocaleTimeString("ru", {
                  hour: "2-digit",
                  minute: "2-digit",
                })}
              </small>
              <span className="ellipsis" title={entry.text}>
                {entry.text}
              </span>
            </div>
          ))
        )}
      </fieldset>
    </SettingsCard>
  );
}

function InboxSettings() {
  const { library, policy, notify, error } = useWorkspace();
  const { value, failure, reload } = useLiveStatus(studio.inbox);
  const [draft, edit] = useState<InboxConfig>();
  const [busy, lock] = useState(false);
  const config = draft ?? value;
  async function run(action: () => Promise<void>) {
    lock(true);
    try {
      await action();
    } catch (e) {
      error(e);
    } finally {
      lock(false);
    }
  }
  return (
    <SettingsCard
      title="Автоимпорт из папки"
      description="Новые аудио и видео из выбранной папки попадут в библиотеку встреч."
    >
      {failure && <small role="alert">Автоимпорт недоступен. {failure}</small>}
      {value && config && (
        <fieldset className="settings-lock" disabled={busy || !!failure}>
          <label className="item">
            <input
              type="checkbox"
              checked={config.enabled}
              onChange={() => edit({ ...config, enabled: !config.enabled })}
            />
            Импортировать автоматически
          </label>
          <div className="line wrap">
            <input
              className="grow"
              aria-label="Путь к папке импорта"
              placeholder="Путь к папке импорта"
              value={config.watch_dir ?? ""}
              onChange={(e) =>
                edit({ ...config, watch_dir: e.target.value || null })
              }
            />
            <button
              className="outline"
              onClick={() =>
                run(async () => {
                  const path = await studio.pickFolder();
                  if (path) edit({ ...config, watch_dir: path });
                })
              }
            >
              <FolderOpen />
              Выбрать папку
            </button>
          </div>
          <label className="item">
            Папка в библиотеке
            <Choices
              label="Папка в библиотеке"
              options={["", ...library.folders]}
              value={config.folder || ""}
              change={(folder) => edit({ ...config, folder: folder || null })}
            />
          </label>
          <label className="item">
            Режим обработки
            <select
              value={config.mode}
              disabled={policy?.force_local_mode}
              onChange={(e) =>
                edit({
                  ...config,
                  mode: e.target.value === "hybrid" ? "hybrid" : "local",
                })
              }
            >
              <option value="local">Локальный</option>
              <option value="hybrid">Гибридный</option>
            </select>
          </label>
          <label className="item">
            <input
              type="checkbox"
              checked={config.auto_summary}
              onChange={() =>
                edit({ ...config, auto_summary: !config.auto_summary })
              }
            />
            Создавать конспект после импорта
          </label>
          {config.mode === "hybrid" && (
            <small>
              В гибридном режиме данные могут отправляться на сервер.
            </small>
          )}
          <div className="line wrap studio-divider" aria-live="polite">
            <span className="tag studio-accent">
              Обработано · {value.processed_count}
            </span>
            <span className="tag">В карантине · {value.quarantined_count}</span>
          </div>
          {value.last_error && <small role="alert">{value.last_error}</small>}
          <div className="line wrap">
            <button
              className="outline"
              disabled={!!draft || value.running || !config.watch_dir}
              onClick={() =>
                run(async () => {
                  reload(await studio.scanInbox());
                })
              }
            >
              {value.running ? "Идёт импорт…" : "Проверить сейчас"}
            </button>
            <button
              className="primary"
              disabled={!draft || (config.enabled && !config.watch_dir)}
              onClick={() =>
                run(async () => {
                  const {
                    enabled,
                    watch_dir,
                    folder,
                    mode,
                    auto_summary,
                    interval_secs,
                  } = config;
                  const latest = await studio.saveInbox({
                    enabled,
                    watch_dir,
                    folder,
                    mode,
                    auto_summary,
                    interval_secs,
                  });
                  edit(undefined);
                  reload(latest);
                  notify("Настройки импорта сохранены");
                })
              }
            >
              Сохранить импорт
            </button>
          </div>
        </fieldset>
      )}
    </SettingsCard>
  );
}
