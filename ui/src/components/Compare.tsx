import { diffArrays } from "diff";
import { useMemo, useState } from "react";
import { useWorkspace } from "../context";
import type { Meeting } from "../model";
import { TemplateSelect } from "./Preflight";
import { Modal, Prose } from "./Common";

type Hunk = { same?: string[]; ours: string[]; theirs: string[] };
export function hunks(a: string, b: string) {
  const parts: Hunk[] = [];
  for (const piece of diffArrays(a.split("\n"), b.split("\n"))) {
    if (!piece.added && !piece.removed)
      parts.push({ same: piece.value, ours: [], theirs: [] });
    else {
      if (!parts.length || parts.at(-1)?.same)
        parts.push({ ours: [], theirs: [] });
      parts.at(-1)![piece.added ? "theirs" : "ours"] = piece.value;
    }
  }
  return parts;
}
export function Merge({ m, close }: { m: Meeting; close: () => void }) {
  const { save } = useWorkspace();
  const [choices, choose] = useState<Record<number, string>>({});
  const field = m.conflictField ?? "summary";
  const parts = useMemo(() => hunks(m[field], m.conflict!), [m, field]);
  const result = parts
    .flatMap(
      (h, i) =>
        h.same ??
        (choices[i] === "Их"
          ? h.theirs
          : choices[i] === "Оба"
            ? [...h.ours, ...h.theirs]
            : h.ours),
    )
    .join("\n");
  return (
    <Modal title="Конфликт синхронизации" close={close}>
      {parts.map((h, i) =>
        h.same ? null : (
          <section key={i} className="hunk">
            <div className="pair">
              <pre>{h.ours.join("\n") || "Удалено"}</pre>
              <pre>{h.theirs.join("\n") || "Удалено"}</pre>
            </div>
            <div className="line">
              {["Мой", "Их", "Оба"].map((c) => (
                <button
                  key={c}
                  aria-pressed={c === (choices[i] ?? "Мой")}
                  onClick={() => choose({ ...choices, [i]: c })}
                >
                  {c}
                </button>
              ))}
            </div>
          </section>
        ),
      )}
      <h3>Итог</h3>
      <pre aria-label="Итог">{result}</pre>
      <button
        className="primary"
        onClick={() => {
          save(m, { [field]: result, conflict: undefined });
          close();
        }}
      >
        Сохранить результат
      </button>
    </Modal>
  );
}

export function Template({
  m,
  close,
  apply,
}: {
  m: Meeting;
  close: () => void;
  apply: (s: string) => void;
}) {
  const { api, error, templates } = useWorkspace();
  const [template, setTemplate] = useState(
    templates.find((t) => t.id === "brief")?.id ??
      templates[1]?.id ??
      templates[0]?.id ??
      "",
  );
  const [candidate, set] = useState<string>();
  const [busy, setBusy] = useState(false);
  return (
    <Modal title="Сменить шаблон" close={close}>
      <div className="line">
        <TemplateSelect
          label="Шаблон конспекта"
          value={template}
          change={(s) => {
            setTemplate(s);
            set(undefined);
          }}
        />
        <button
          disabled={busy}
          onClick={() => {
            setBusy(true);
            api
              .generate(m, template)
              .then(set)
              .catch(error)
              .finally(() => setBusy(false));
          }}
        >
          Сравнить
        </button>
      </div>
      {candidate !== undefined && (
        <>
          <div className="pair">
            <section>
              <h3>Текущий</h3>
              <Prose text={m.summary} />
            </section>
            <section>
              <h3>Новый</h3>
              <Prose text={candidate} />
            </section>
          </div>
          {hunks(m.summary, candidate).map((h, i) =>
            h.same ? null : (
              <div key={i} className="hunk">
                {h.ours.map((s, j) => (
                  <del key={j}>{s}</del>
                ))}
                {h.theirs.map((s, j) => (
                  <ins key={j}>{s}</ins>
                ))}
              </div>
            ),
          )}
          <div className="line">
            <button onClick={close}>Оставить текущий</button>
            <button
              className="primary"
              onClick={() => {
                apply(candidate);
                close();
              }}
            >
              Применить новый
            </button>
          </div>
        </>
      )}
    </Modal>
  );
}
