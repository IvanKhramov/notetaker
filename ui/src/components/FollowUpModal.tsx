import { useState } from "react";
import { Copy } from "lucide-react";
import type { FollowUpKind } from "../api/bridge";
import { useWorkspace } from "../context";
import type { Meeting } from "../model";
import { Modal } from "./Common";

const formats: Record<FollowUpKind, string> = {
  email: "Email",
  messenger: "Мессенджер",
  actions: "Задачи (офлайн)",
  brief: "Краткий бриф",
};

export function FollowUpModal({
  meeting,
  close,
}: {
  meeting: Meeting;
  close: () => void;
}) {
  const { api, policy, copy, waitForSaves } = useWorkspace();
  const [kind, setKind] = useState<FollowUpKind>("email");
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const offline = kind === "actions";
  async function generate() {
    setBusy(true);
    setError("");
    setDraft("");
    try {
      await waitForSaves();
      setDraft(await api.generateFollowup(meeting.id, kind, offline));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal title="Follow-up" close={close}>
      <div className="line wrap">
        <select
          aria-label="Формат follow-up"
          className="grow"
          value={kind}
          disabled={busy}
          onChange={(event) => {
            setKind(event.target.value as FollowUpKind);
            setError("");
            setDraft("");
          }}
        >
          {Object.entries(formats).map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>
        <button className="primary" disabled={busy} onClick={generate}>
          {busy ? "Готовим…" : "Сформировать"}
        </button>
      </div>
      <small>
        {offline
          ? "Без модели и сети."
          : api.demo
            ? "Деморежим, без отправки данных."
            : meeting.hybrid && !policy?.force_local_mode
              ? "Заметки и конспект могут быть переданы внешней модели."
              : "Только локальная модель."}
      </small>
      {error && (
        <p className="danger" role="alert">
          {error}
        </p>
      )}
      {draft && (
        <div className="follow-up-preview">
          <textarea
            aria-label="Черновик follow-up"
            rows={10}
            value={draft}
            readOnly
          />
          <button
            className="outline"
            disabled={busy}
            onClick={() => copy(draft)}
          >
            <Copy /> Копировать
          </button>
        </div>
      )}
    </Modal>
  );
}
