import { Lock } from "lucide-react";
import { useEffect, useState } from "react";
import { useWorkspace } from "../context";
import type { Mode } from "../api/desktop";

export function useMode(folder: string, app?: string, template?: string) {
  const { api, library } = useWorkspace();
  const [result, set] = useState<Mode>();
  const [failure, fail] = useState("");
  useEffect(() => {
    let active = true;
    set(undefined);
    fail("");
    api
      .preflight({ folder: folder || undefined, app, template })
      .then((v) => {
        if (active) set(v);
      })
      .catch((e) => {
        if (active) fail(String(e));
      });
    return () => {
      active = false;
    };
  }, [api, folder, app, template, library.preferences.provider]);
  return { result, failure };
}
export function PolicyBadge() {
  return (
    <small className="badge badge-policy">
      <Lock />
      Задано политикой организации
    </small>
  );
}
export function ModeInfo({ result, failure }: ReturnType<typeof useMode>) {
  return (
    <>
      {failure ? (
        <small role="alert">{failure}</small>
      ) : !result ? (
        "Проверка…"
      ) : (
        <>
          {result.effective_mode.toLowerCase() === "local" ? "Local" : "Hybrid"}
          {result.locked_by_policy.length > 0 && <PolicyBadge />}
          {result.warnings.map((w) => (
            <small key={w} role="alert">
              {w}
            </small>
          ))}
        </>
      )}
    </>
  );
}
export function TemplateSelect({
  label,
  value,
  change,
}: {
  label: string;
  value: string;
  change: (s: string) => void;
}) {
  const { templates } = useWorkspace();
  return (
    <select
      aria-label={label}
      value={value}
      onChange={(e) => change(e.target.value)}
    >
      {templates.map((t) => (
        <option key={t.id} value={t.id} title={t.description}>
          {t.name}
        </option>
      ))}
    </select>
  );
}
