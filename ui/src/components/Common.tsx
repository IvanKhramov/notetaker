import { useLayoutEffect, useRef, type ReactNode } from "react";
import { X } from "lucide-react";
import Markdown from "react-markdown";

export function Prose({ text }: { text: string }) {
  return (
    <div className="prose">
      <Markdown
        skipHtml
        components={{
          img: () => null,
          a: ({ children }) => <span>{children}</span>,
        }}
      >
        {text}
      </Markdown>
    </div>
  );
}
export function Modal({
  title,
  close,
  children,
  drawer = false,
}: {
  title: string;
  close: () => void;
  children: ReactNode;
  drawer?: boolean;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  return (
    <dialog
      ref={ref}
      className={drawer ? "drawer" : ""}
      aria-label={title}
      onCancel={(e) => {
        e.preventDefault();
        close();
      }}
    >
      <div className="line dialog-header">
        <h2 className="grow">{title}</h2>
        <button className="icon-pill" aria-label="Закрыть" onClick={close}>
          <X />
        </button>
      </div>
      {children}
    </dialog>
  );
}
export function SettingsCard({
  title,
  description,
  children,
}: {
  title: string;
  description?: string;
  children: ReactNode;
}) {
  return (
    <section className="settings-card">
      <header>
        <h3>{title}</h3>
        {description && <small>{description}</small>}
      </header>
      {children}
    </section>
  );
}

export function Choices({
  label,
  value,
  options,
  change,
}: {
  label: string;
  value: string;
  options: string[];
  change: (value: string) => void;
}) {
  return (
    <select
      aria-label={label}
      value={value}
      onChange={(e) => change(e.target.value)}
    >
      {options.map((s) => (
        <option value={s} key={s}>
          {s || "Без папки"}
        </option>
      ))}
    </select>
  );
}
export function Meter({ name, value }: { name: string; value: number }) {
  return (
    <span className="meter">
      {name}
      <meter min={0} max={1} aria-label={name} value={value} />
    </span>
  );
}
