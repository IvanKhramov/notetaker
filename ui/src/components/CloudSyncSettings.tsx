import { Modal } from "./Common";
import type { Disclosure } from "../api/desktop";
import { useEffect, useState } from "react";
import {
  Cloud,
  Copy,
  ExternalLink,
  Lock,
  RefreshCw,
  Trash2,
} from "lucide-react";
import type { CloudAuthCodeEvent } from "../api/bridge";
import { useWorkspace } from "../context";
import {
  everythingExportSelection,
  type CloudProviderKind,
  type CloudTargetConfig,
  type CloudTargetStatus,
  type ExportSelection,
} from "../model";

const exportFields: {
  key: keyof ExportSelection;
  label: string;
  hint?: string;
}[] = [
  { key: "summary", label: "Конспект" },
  { key: "transcript", label: "Транскрипт (MD + JSON)" },
  { key: "notes", label: "Заметки" },
  { key: "chat", label: "Вопросы и чат" },
  { key: "tasks", label: "Задачи и решения" },
  { key: "bookmarks", label: "Закладки" },
  { key: "analyses", label: "Анализы другой нейронкой" },
  { key: "attachments", label: "Вложения" },
  { key: "audio", label: "Аудиозаписи", hint: "может занимать десятки МБ" },
  {
    key: "ai_bundle",
    label: "AI-пакет (bundle.md + bundle.json)",
    hint: "готово для внешних нейронок",
  },
];

const providerTitle = (kind: CloudProviderKind) =>
  kind === "yandex_disk" ? "Яндекс Диск" : "Google Drive";

const filePlural = new Intl.PluralRules("ru");
function fileCount(count: number) {
  const form = filePlural.select(count);
  return (
    count +
    " " +
    (form === "one" ? "файл" : form === "few" ? "файла" : "файлов")
  );
}

function fileSize(bytes: number) {
  const unit =
    bytes >= 1024 ** 3 ? 3 : bytes >= 1024 ** 2 ? 2 : bytes >= 1024 ? 1 : 0;
  return (
    (bytes / 1024 ** unit).toLocaleString("ru", { maximumFractionDigits: 1 }) +
    " " +
    ["Б", "КБ", "МБ", "ГБ"][unit]
  );
}

export function CloudSyncSettings() {
  const { api, copy, notify, error } = useWorkspace();
  const [preview, show] = useState<{
    target: CloudTargetConfig;
    data: Disclosure;
    action: "auto_upload" | "include_local" | "sync_now";
  }>();
  const [targets, setTargets] = useState<CloudTargetStatus[]>([]);
  const [connecting, setConnecting] = useState<CloudProviderKind | null>(null);
  const [authCode, setAuthCode] = useState<CloudAuthCodeEvent | null>(null);
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [customClientId, setCustomClientId] = useState("");
  const [customClientSecret, setCustomClientSecret] = useState("");

  useEffect(() => {
    let cancelled = false;
    api
      .cloudTargets?.()
      .then((list) => {
        if (!cancelled) setTargets(list);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, [api]);

  async function connect(provider: CloudProviderKind) {
    if (!api.cloudConnect || connecting) return;
    setConnecting(provider);
    setAuthCode(null);
    try {
      let added = await api.cloudConnect({
        provider,
        clientId: customClientId.trim() || undefined,
        clientSecret: customClientSecret.trim() || undefined,
        onCode: (payload) => setAuthCode(payload),
      });
      if (
        added.target.auto_upload &&
        api.cloudSaveTarget &&
        !targets.some((t) => t.target.id === added.target.id)
      )
        added = await api.cloudSaveTarget({
          ...added.target,
          auto_upload: false,
        });
      setTargets((old) => [
        ...old.filter((t) => t.target.id !== added.target.id),
        added,
      ]);
      setCustomClientId("");
      setCustomClientSecret("");
      notify(`Подключено: ${added.target.label}`);
    } catch (e) {
      error(e);
    } finally {
      setConnecting(null);
      setAuthCode(null);
    }
  }

  function cancelConnect() {
    void api.cloudCancelConnect?.().catch(() => undefined);
    setConnecting(null);
    setAuthCode(null);
  }

  async function updateTarget(next: CloudTargetConfig) {
    setTargets((old) =>
      old.map((item) =>
        item.target.id === next.id ? { ...item, target: next } : item,
      ),
    );
    try {
      const saved = await api.cloudSaveTarget?.(next);
      if (saved) {
        setTargets((old) =>
          old.map((item) => (item.target.id === next.id ? saved : item)),
        );
      }
    } catch (e) {
      setTargets(targets);
      error(e);
    }
  }

  function toggleAll(target: CloudTargetConfig, checked: boolean) {
    const selection: ExportSelection = checked
      ? everythingExportSelection()
      : {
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
        };
    void updateTarget({ ...target, selection });
  }

  function toggleField(
    target: CloudTargetConfig,
    key: keyof ExportSelection,
    checked: boolean,
  ) {
    const base: ExportSelection = target.selection.all
      ? everythingExportSelection()
      : { ...target.selection };
    const next: ExportSelection = { ...base, [key]: checked, all: false };
    const allChecked = exportFields.every((f) => next[f.key]);
    void updateTarget({ ...target, selection: { ...next, all: allChecked } });
  }

  async function syncNow(targetId?: string) {
    if (!api.cloudSyncNow || syncingId) return;
    setSyncingId(targetId ?? "all");
    try {
      const reports = await api.cloudSyncNow({ targetId });
      const uploaded = reports.reduce((sum, r) => sum + r.uploaded, 0);
      const failed = reports.reduce((sum, r) => sum + r.failed, 0);
      const refreshed = await api.cloudTargets?.();
      if (refreshed) setTargets(refreshed);
      notify(
        failed > 0
          ? `Выгружено файлов: ${uploaded}, ошибок: ${failed}`
          : `Выгрузка завершена · обновлено файлов: ${uploaded}`,
      );
    } catch (e) {
      error(e);
    } finally {
      setSyncingId(null);
    }
  }

  async function disconnect(id: string) {
    try {
      await api.cloudDisconnect?.(id);
      setTargets((old) => old.filter((item) => item.target.id !== id));
      notify("Подключение диска удалено");
    } catch (e) {
      error(e);
    }
  }

  return (
    <article className="settings-card cloud-section">
      {preview && (
        <Modal
          title={"Проверка выгрузки · " + preview.data.target_label}
          close={() => show(undefined)}
        >
          <dl className="sync-stats">
            <div>
              <dt>Встречи</dt>
              <dd>{preview.data.total_meetings}</dd>
            </div>
            <div>
              <dt>Файлы</dt>
              <dd>{preview.data.total_files}</dd>
            </div>
            <div>
              <dt>Размер</dt>
              <dd title={preview.data.total_bytes + " Б"}>
                {fileSize(preview.data.total_bytes)}
              </dd>
            </div>
          </dl>
          <p
            className={
              "badge " +
              (preview.data.local_included ? "badge-warning" : "badge-policy")
            }
          >
            <Lock /> Local · включено {preview.data.local_included}, пропущено{" "}
            {preview.data.local_skipped}
          </p>
          <ul className="sync-categories">
            {preview.data.categories.map((c) => (
              <li className="line" key={c.key}>
                <span className="grow">
                  {exportFields.find((field) => field.key === c.label)?.label ??
                    c.label}
                </span>
                <small>{fileCount(c.files)}</small>
                <small title={c.bytes + " Б"}>{fileSize(c.bytes)}</small>
              </li>
            ))}
          </ul>
          {preview.data.sample_titles.length > 0 && (
            <p className="muted">{preview.data.sample_titles.join(" · ")}</p>
          )}
          <div className="dialog-actions line wrap">
            <button onClick={() => show(undefined)}>Отмена</button>
            <button
              className="primary"
              onClick={() => {
                const current = preview;
                show(undefined);
                if (current.action === "auto_upload") {
                  void updateTarget({ ...current.target, auto_upload: true });
                } else if (current.action === "include_local") {
                  void updateTarget({ ...current.target, include_local: true });
                } else {
                  void syncNow(current.target.id);
                }
              }}
            >
              {preview.action === "auto_upload"
                ? "Включить автовыгрузку"
                : preview.action === "include_local"
                  ? "Разрешить выгрузку Local"
                  : "Выгрузить сейчас"}
            </button>
          </div>
        </Modal>
      )}
      <div className="line wrap">
        <Cloud />
        <h3 className="grow">Автовыгрузка на облачный диск</h3>
        {targets.length > 0 && (
          <button
            type="button"
            disabled={syncingId !== null}
            onClick={() => void syncNow()}
          >
            <RefreshCw />
            {syncingId === "all" ? "Выгружаю…" : "Выгрузить всё сейчас"}
          </button>
        )}
      </div>
      <p className="muted">
        Войдите через браузер и выберите, что выгружать для каждого аккаунта.
      </p>

      <div className="line wrap">
        <button
          type="button"
          className="primary"
          disabled={connecting !== null || !api.cloudConnect}
          onClick={() => void connect("yandex_disk")}
        >
          {connecting === "yandex_disk"
            ? "Ожидаю вход в браузере…"
            : "Подключить Яндекс Диск"}
        </button>
        <button
          type="button"
          className="primary"
          disabled={connecting !== null || !api.cloudConnect}
          onClick={() => void connect("google_drive")}
        >
          {connecting === "google_drive"
            ? "Ожидаю вход в браузере…"
            : "Подключить Google Drive"}
        </button>
        <button
          type="button"
          aria-expanded={showAdvanced}
          onClick={() => setShowAdvanced((v) => !v)}
        >
          {showAdvanced ? "Скрыть доп. настройки" : "Дополнительно"}
        </button>
        {connecting && (
          <button type="button" onClick={cancelConnect}>
            Отмена
          </button>
        )}
      </div>

      {authCode && (
        <div className="cloud-auth-banner column" role="status">
          <strong>Код подтверждения для браузера:</strong>
          <div className="line wrap">
            <code className="cloud-auth-code">{authCode.user_code}</code>
            <button
              type="button"
              className="primary"
              onClick={() => copy(authCode.user_code)}
            >
              <Copy />
              Скопировать код
            </button>
            <button
              type="button"
              onClick={() => void api.openUrl?.(authCode.verification_url)}
            >
              <ExternalLink />
              Открыть ya.ru/device
            </button>
          </div>
          <small className="muted">
            Если код не подставился в браузере автоматически, скопируйте его
            выше и вставьте на открывшейся странице.
          </small>
        </div>
      )}

      {showAdvanced && (
        <div className="cloud-advanced">
          <small className="muted">
            Оставьте пустым для стандартного входа через браузер. Укажите свои
            OAuth-данные только если используете собственное приложение в Яндекс
            OAuth или Google Cloud.
          </small>
          <div className="line wrap">
            <input
              className="grow"
              aria-label="Свой OAuth Client ID"
              placeholder="Свой OAuth Client ID (опционально)"
              value={customClientId}
              onChange={(e) => setCustomClientId(e.target.value)}
            />
            <input
              className="grow"
              type="password"
              aria-label="Свой OAuth Client Secret"
              placeholder="Client Secret (опционально)"
              value={customClientSecret}
              onChange={(e) => setCustomClientSecret(e.target.value)}
            />
          </div>
        </div>
      )}

      {targets.map((status) => {
        const t = status.target;
        const allChecked =
          t.selection.all || exportFields.every((f) => t.selection[f.key]);
        return (
          <div key={t.id} className="cloud-card">
            <div className="line wrap">
              <span className="tag">{providerTitle(t.provider)}</span>
              <strong className="grow">{t.label}</strong>
              <small className="muted">
                {status.authorized ? "Авторизован" : "Требуется вход"}
              </small>
              <button
                type="button"
                disabled={syncingId !== null}
                onClick={() => {
                  if (status.synced_files === 0 && !status.last_sync_at) {
                    api
                      .disclosure(t.id)
                      .then((data) =>
                        show({ target: t, data, action: "sync_now" }),
                      )
                      .catch(error);
                  } else {
                    void syncNow(t.id);
                  }
                }}
              >
                <RefreshCw />
                {syncingId === t.id ? "Выгружаю…" : "Выгрузить"}
              </button>
              <button
                type="button"
                className="danger"
                aria-label={`Отключить ${t.label}`}
                onClick={() => void disconnect(t.id)}
              >
                <Trash2 />
              </button>
            </div>

            <div className="line wrap">
              <label className="grow">
                <small className="muted">Папка на диске</small>
                <input
                  aria-label={`Папка на диске для ${t.label}`}
                  value={t.remote_root}
                  onChange={(e) =>
                    void updateTarget({ ...t, remote_root: e.target.value })
                  }
                />
              </label>
              <label className="checkbox-item">
                <input
                  type="checkbox"
                  checked={t.auto_upload}
                  onChange={(e) =>
                    e.target.checked
                      ? api
                          .disclosure(t.id)
                          .then((data) =>
                            show({ target: t, data, action: "auto_upload" }),
                          )
                          .catch(error)
                      : void updateTarget({ ...t, auto_upload: false })
                  }
                />
                Выгружать автоматически
              </label>
              <label className="checkbox-item">
                <input
                  type="checkbox"
                  checked={t.include_local}
                  onChange={(e) =>
                    e.target.checked
                      ? api
                          .disclosure(t.id)
                          .then((data) =>
                            show({ target: t, data, action: "include_local" }),
                          )
                          .catch(error)
                      : void updateTarget({ ...t, include_local: false })
                  }
                />
                Включая Local-встречи
              </label>
            </div>

            <div className="checkbox-grid">
              <label className="checkbox-item strong">
                <input
                  type="checkbox"
                  checked={allChecked}
                  onChange={(e) => toggleAll(t, e.target.checked)}
                />
                Выгружать всё
              </label>
              {exportFields.map((f) => (
                <label key={f.key} className="checkbox-item">
                  <input
                    type="checkbox"
                    checked={t.selection.all || t.selection[f.key]}
                    onChange={(e) => toggleField(t, f.key, e.target.checked)}
                  />
                  <span>
                    {f.label}
                    {f.hint && <small className="muted"> · {f.hint}</small>}
                  </span>
                </label>
              ))}
            </div>

            <small className="muted">
              Файлов синхронизировано: {status.synced_files}
              {status.last_sync_at
                ? ` · последняя выгрузка: ${new Date(status.last_sync_at).toLocaleString("ru")}`
                : ""}
              {status.last_skipped_local > 0
                ? ` · пропущено Local: ${status.last_skipped_local}`
                : ""}
            </small>
            {status.last_error && (
              <small className="danger-text">Ошибка: {status.last_error}</small>
            )}
          </div>
        );
      })}
    </article>
  );
}
