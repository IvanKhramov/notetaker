import { useEffect, useState } from "react";
import type { Hotkeys } from "../api/desktop";
import { useWorkspace } from "../context";
import { Modal } from "./Common";
import "../styles/power-ux.css";

function Shortcuts({
  title,
  rows,
}: {
  title: string;
  rows: [string, string | undefined][];
}) {
  return (
    <section>
      <h3>{title}</h3>
      <dl>
        {rows.map(([name, keys]) => (
          <div key={name}>
            <dt>{name}</dt>
            <dd>
              {keys ? (
                keys.split("+").map((key, i) => <kbd key={i}>{key.trim()}</kbd>)
              ) : (
                <small>Не задано</small>
              )}
            </dd>
          </div>
        ))}
      </dl>
    </section>
  );
}

export function ShortcutsModal({ close }: { close: () => void }) {
  const { api, library } = useWorkspace();
  const [keys, setKeys] = useState<Hotkeys>();
  const [failed, setFailed] = useState(false);
  const { dictationEnabled, dictationHotkey } = library.preferences;
  const mac = navigator.platform.includes("Mac");
  const mod = mac ? "⌘" : "Ctrl";
  useEffect(() => {
    api
      .hotkeys()
      .then(setKeys)
      .catch(() => setFailed(true));
  }, [api]);
  return (
    <Modal title="Сочетания клавиш" close={close}>
      <div className="shortcuts-grid">
        <Shortcuts
          title="Навигация"
          rows={[
            ["Поиск и команды", mod + "+K"],
            ["Чат", mod + "+J"],
            ["Настройки", mod + "+,"],
            ["Боковая панель", mod + "+\\"],
            ["Назад", mac ? "⌘+[" : "Alt+←"],
            ["Вперёд", mac ? "⌘+]" : "Alt+→"],
            ["Выбрать диапазон", "Shift+Клик"],
            ["Сочетания клавиш", "?"],
            ["Закрыть окно или выйти из фокуса", "Esc"],
          ]}
        />
        <div>
          <Shortcuts
            title="Встреча и редактор"
            rows={[
              ["Режим фокуса", mod + "+Shift+F"],
              ["Найти в документе", mod + "+F"],
              ["Полужирный", mod + "+B"],
              ["Курсив", mod + "+I"],
            ]}
          />
          <Shortcuts
            title="Запись и диктовка"
            rows={[
              ["Запись", keys?.hotkey],
              ["Конспект", keys?.recap_hotkey],
              ["Закладка", keys?.bookmark_hotkey],
              ["Диктовка", dictationEnabled ? dictationHotkey : undefined],
            ]}
          />
          {(failed || keys?.error) && (
            <small role="alert">
              {keys?.error || "Не удалось загрузить глобальные сочетания."}
            </small>
          )}
        </div>
      </div>
    </Modal>
  );
}
