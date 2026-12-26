import { useContext, useEffect, useState } from "react";
import { Copy, Plus, Trash2 } from "lucide-react";
import {
  isPreview,
  studio,
  studioError,
  type StudioTemplate,
} from "../api/studio";
import { Modal, Prose, SettingsCard } from "./Common";
import { Context } from "../context";

const empty: StudioTemplate = {
  id: "",
  name: "",
  description: "",
  body: "",
  builtin: false,
};

export function TemplateStudio() {
  const workspace = useContext(Context);
  const [items, setItems] = useState<StudioTemplate[]>([]);
  const [selected, select] = useState("");
  const [draft, edit] = useState(empty);
  const [busy, setBusy] = useState(true);
  const [message, report] = useState("");
  const [error, fail] = useState("");
  const [confirm, ask] = useState(false);
  const current = items.find((t) => t.id === selected);
  const creating = !current;
  const dirty = draft !== (current ?? empty);
  function choose(item = empty) {
    select(item.id);
    edit(item);
    report("");
    fail("");
  }
  useEffect(() => {
    let active = true;
    studio
      .templates()
      .then((list) => {
        if (active) {
          setItems(list);
          choose(list[0]);
        }
      })
      .catch((e) => {
        if (active) fail(studioError(e));
      })
      .finally(() => {
        if (active) setBusy(false);
      });
    return () => {
      active = false;
    };
  }, []);

  function patch(change: Partial<StudioTemplate>) {
    edit({ ...draft, ...change });
    report("");
  }
  const problem = !/^[a-z0-9_-]{1,48}$/.test(draft.id)
    ? "До 48 символов: строчные латинские буквы, цифры, дефис и подчёркивание."
    : creating &&
        items.some((t) => t.id.toLowerCase() === draft.id.toLowerCase())
      ? "Такой идентификатор уже занят."
      : new TextEncoder().encode(draft.body).length > 65536
        ? "Инструкция не должна превышать 64 КБ."
        : !draft.name.trim() || !draft.description.trim() || !draft.body.trim()
          ? "Заполните название, описание и инструкцию."
          : "";

  async function update(
    action: () => Promise<unknown>,
    id: string,
    success: string,
  ) {
    setBusy(true);
    fail("");
    report("");
    try {
      await action();
      const [list] = await Promise.all([
        studio.templates(),
        workspace?.reloadTemplates(),
      ]);
      setItems(list);
      choose(list.find((t) => t.id === id) ?? list[0]);
      report(success);
    } catch (e) {
      fail(studioError(e));
    } finally {
      setBusy(false);
    }
  }
  function duplicate(item: StudioTemplate) {
    const base = item.id.slice(0, 36).toLowerCase();
    let id = base + "-copy";
    for (let n = 2; items.some((t) => t.id === id); n++)
      id = base + "-copy-" + n;
    const copy = { ...item, id, name: item.name + " · копия", builtin: false };
    void update(
      () => studio.duplicateTemplate(item.id, copy),
      id,
      "Копия создана",
    );
  }

  return (
    <SettingsCard
      title="Шаблоны конспектов"
      description={
        isPreview()
          ? "Деморежим. Изменения действуют до перезагрузки страницы."
          : "Чтобы изменить встроенный шаблон, создайте копию."
      }
    >
      {!items.length && busy && <small role="status">Загрузка шаблонов…</small>}
      {error && (
        <p role="alert" className="danger">
          {error}
        </p>
      )}
      {!!items.length && (
        <fieldset className="settings-lock template-studio" disabled={busy}>
          <div className="line wrap">
            <select
              className="grow"
              aria-label="Выбор шаблона"
              value={selected}
              disabled={dirty}
              onChange={(e) =>
                choose(items.find((t) => t.id === e.target.value))
              }
            >
              {creating && <option value="">Новый шаблон</option>}
              {[true, false].map((builtin) => (
                <optgroup
                  key={String(builtin)}
                  label={builtin ? "Встроенные" : "Мои шаблоны"}
                >
                  {items
                    .filter((t) => t.builtin === builtin)
                    .map((t) => (
                      <option key={t.id} value={t.id}>
                        {t.name}
                      </option>
                    ))}
                </optgroup>
              ))}
            </select>
            <button
              className="outline"
              disabled={creating || dirty}
              onClick={() => choose()}
            >
              <Plus />
              Новый шаблон
            </button>
          </div>
          {current && (
            <div className="line wrap">
              <span className="tag studio-accent">
                {current.builtin ? "Встроенный" : "Свой шаблон"}
              </span>
              <small className="grow">{current.id}</small>
              <button disabled={dirty} onClick={() => duplicate(current)}>
                <Copy />
                Дублировать
              </button>
              {!current.builtin && (
                <button
                  className="danger"
                  aria-label="Удалить шаблон"
                  onClick={() => ask(true)}
                >
                  <Trash2 />
                </button>
              )}
            </div>
          )}
          <div className={draft.builtin ? "settings-lock" : "template-edit"}>
            {draft.builtin ? (
              <small>{draft.description}</small>
            ) : (
              <div className="settings-lock">
                {creating && (
                  <label>
                    Идентификатор
                    <input
                      placeholder="team-weekly"
                      value={draft.id}
                      onChange={(e) => patch({ id: e.target.value })}
                    />
                  </label>
                )}
                <label>
                  Название шаблона
                  <input
                    value={draft.name}
                    onChange={(e) => patch({ name: e.target.value })}
                  />
                </label>
                <label>
                  Описание
                  <input
                    value={draft.description}
                    onChange={(e) => patch({ description: e.target.value })}
                  />
                </label>
                <label>
                  Инструкция для AI
                  <textarea
                    rows={7}
                    value={draft.body}
                    onChange={(e) => patch({ body: e.target.value })}
                  />
                </label>
                {problem && (
                  <small className={dirty ? "danger" : ""}>{problem}</small>
                )}
                <div className="line wrap">
                  <button
                    disabled={!dirty && !creating}
                    onClick={() => choose(current ?? items[0])}
                  >
                    Отмена
                  </button>
                  <button
                    className="primary"
                    disabled={!!problem || !dirty}
                    onClick={() =>
                      update(
                        () =>
                          studio.saveTemplate({
                            ...draft,
                            name: draft.name.trim(),
                            description: draft.description.trim(),
                            body: draft.body.trim(),
                          }),
                        draft.id,
                        "Шаблон сохранён",
                      )
                    }
                  >
                    Сохранить шаблон
                  </button>
                </div>
              </div>
            )}
            <article
              className="template-preview"
              aria-label="Предпросмотр шаблона"
            >
              <small>Предпросмотр инструкции</small>
              <h3>{draft.name || "Новый шаблон"}</h3>
              <Prose text={draft.body || "Здесь появится текст инструкции."} />
            </article>
          </div>
          <small role="status">{busy ? "Загрузка…" : message}</small>
        </fieldset>
      )}
      {confirm && current && (
        <Modal title="Удалить шаблон?" close={() => ask(false)}>
          <p>
            Шаблон «{current.name}» будет удалён. Существующие конспекты
            сохранятся.
          </p>
          <div className="dialog-actions line">
            <button onClick={() => ask(false)}>Оставить</button>
            <button
              className="danger"
              onClick={() => {
                ask(false);
                void update(
                  () => studio.deleteTemplate(current.id),
                  "",
                  "Шаблон удалён",
                );
              }}
            >
              Удалить
            </button>
          </div>
        </Modal>
      )}
    </SettingsCard>
  );
}
