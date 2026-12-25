import { useEffect, useState, type ReactNode } from "react";
import { useWorkspace } from "../context";
import { PolicyBadge } from "./Preflight";
import { Choices } from "./Common";
import type { Feed, Hotkeys, Preset, Remote } from "../api/desktop";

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
      <fieldset className="column" disabled={busy}>
        <h3>Подписки ICS</h3>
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
      <div className="column">
        <h3>Словарь</h3>
        {items.map((p) => (
          <label key={p.id}>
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
        <label>
          <input type="checkbox" checked={itn} onChange={() => toggle(!itn)} />{" "}
          ITN · Преобразовывать числа и даты
        </label>
        <button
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
        <div className="line wrap">
          <input
            aria-label="Термин"
            placeholder="Термин"
            value={term}
            onChange={(e) => word(e.target.value)}
          />
          <input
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
      </div>
    </Guard>
  );
}
export function DesktopSettings() {
  const { api, library, saveCalls, notify, error, copy, policy, settings } =
    useWorkspace();
  const p = library.preferences;
  const [keys, setKeys] = useState<Hotkeys>(),
    [app, edit] = useState(""),
    [client, choose] = useState("claude"),
    [scope, folder] = useState("");
  const [dictation, dictate] = useState(!!p.dictationEnabled),
    [hotkey, bind] = useState(p.dictationHotkey ?? "");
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
    <div className="column">
      <Guard fields={["detect_calls", "auto_record_apps"]}>
        <h3>Звонки</h3>
        <label>
          <input
            type="checkbox"
            checked={!!p.detectCalls}
            onChange={(e) => saveCalls(e.target.checked, apps).catch(error)}
          />{" "}
          Обнаруживать звонки
        </label>
        <p>Автозапись только для выбранных приложений</p>
        {apps.map((a) => (
          <button
            key={a}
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
        <div className="line wrap">
          <input
            aria-label="Приложение"
            placeholder="Например, Zoom"
            value={app}
            onChange={(e) => edit(e.target.value)}
          />
          <button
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
      </Guard>
      <Guard fields={["hotkey", "recap_hotkey", "bookmark_hotkey"]}>
        <h3>Глобальные сочетания клавиш</h3>
        {keys?.error && <p role="alert">{keys.error}</p>}
        {keys && (
          <>
            {" "}
            {(["hotkey", "recap_hotkey", "bookmark_hotkey"] as const).map(
              (k, i) => (
                <label className="item" key={k}>
                  {["Запись", "Конспект", "Закладка"][i]}
                  <input
                    value={keys[k] ?? ""}
                    onChange={(e) => setKeys({ ...keys, [k]: e.target.value })}
                  />
                </label>
              ),
            )}
            <button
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
      </Guard>
      <h3>MCP</h3>
      <div className="line wrap">
        <select
          aria-label="Клиент MCP"
          value={client}
          onChange={(e) => choose(e.target.value)}
        >
          <option value="claude">Claude Code</option>
          <option value="codex">Codex</option>
          <option value="cursor">Cursor</option>
        </select>
        <Choices
          label="Область MCP"
          options={["", ...library.folders]}
          value={scope}
          change={folder}
        />
        <button
          onClick={() =>
            api
              .mcp(client, scope || undefined)
              .then((v) => copy(v.snippet))
              .catch(error)
          }
        >
          Копировать конфигурацию MCP
        </button>
        <button
          onClick={() =>
            api
              .mcp(client, scope || undefined)
              .then((v) => copy(v.skill_install))
              .catch(error)
          }
        >
          Копировать команду SKILL.md
        </button>
      </div>
      <Guard fields={["dictation_enabled"]}>
        <label>
          <input
            type="checkbox"
            checked={dictation}
            onChange={() => dictate(!dictation)}
          />{" "}
          Диктовка
        </label>
        {dictation && (
          <input
            aria-label="Сочетание для диктовки"
            placeholder="Сочетание клавиш"
            value={hotkey}
            onChange={(e) => bind(e.target.value)}
          />
        )}
        <button
          onClick={() =>
            api
              .saveDictation(dictation, hotkey)
              .then(() => {
                settings({
                  dictationEnabled: dictation,
                  dictationHotkey: hotkey,
                });
                notify("Диктовка сохранена");
              })
              .catch(error)
          }
        >
          Сохранить диктовку
        </button>
      </Guard>
      {remote && (
        <Guard
          fields={["asr_mode", "asr_url"]}
          locked={policy?.force_local_mode}
        >
          <label>
            <input
              type="checkbox"
              checked={remote.enabled}
              onChange={() =>
                configure({ ...remote, enabled: !remote.enabled })
              }
            />{" "}
            Удалённое распознавание (Remote ASR)
          </label>
          {remote.enabled && (
            <>
              <p>В Hybrid аудио отправляется на указанный сервер.</p>
              <Choices
                label="Провайдер ASR"
                options={["openai", "speechkit"]}
                value={remote.provider}
                change={(provider) => {
                  secret("");
                  configure({ ...remote, provider, base_url: "" });
                }}
              />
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
              <input
                type="password"
                autoComplete="off"
                aria-label="Ключ ASR"
                placeholder="Ключ ASR"
                value={key}
                onChange={(e) => secret(e.target.value)}
              />
            </>
          )}
          <button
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
        </Guard>
      )}
    </div>
  );
}
