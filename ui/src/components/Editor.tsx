import { useEditor, EditorContent } from "@tiptap/react";
import StarterKit from "@tiptap/starter-kit";
import TaskList from "@tiptap/extension-task-list";
import TaskItem from "@tiptap/extension-task-item";
import Placeholder from "@tiptap/extension-placeholder";
import Image from "@tiptap/extension-image";
import { Markdown } from "@tiptap/markdown";
import { useEffect, useState, type RefObject } from "react";
import { ArrowDown, ArrowUp, X } from "lucide-react";

export function Editor({
  text,
  update,
  readOnly = false,
  label,
}: {
  text: string;
  update: (s: string) => void;
  readOnly?: boolean;
  label: string;
}) {
  const editor = useEditor({
    extensions: [
      StarterKit.configure({ link: { openOnClick: false } }),
      TaskList,
      TaskItem.configure({
        nested: true,
        a11y: { checkboxLabel: (node) => node.textContent },
        onReadOnlyChecked: (node, checked) => {
          const current = editor;
          if (!current) return false;
          current.state.doc.descendants((child, pos) => {
            if (
              child === node ||
              (child.type === node.type && child.content === node.content)
            )
              current.view.dispatch(
                current.state.tr.setNodeMarkup(pos, undefined, {
                  ...node.attrs,
                  checked,
                }),
              );
          });
          return true;
        },
      }),
      Placeholder.configure({
        placeholder: "Начните писать или добавьте задачу…",
      }),
      Image,
      Markdown,
    ],
    content: text,
    contentType: "markdown",
    editable: !readOnly,
    editorProps: {
      attributes: {
        "aria-label": label,
        role: "textbox",
        "aria-multiline": "true",
      },
    },
    onUpdate: ({ editor }) => update(editor.getMarkdown()),
  });
  useEffect(() => {
    if (editor && editor.getMarkdown() !== text)
      editor.commands.setContent(text, {
        contentType: "markdown",
        emitUpdate: false,
      });
  }, [editor, text]);
  if (!editor) return null;
  return (
    <>
      {!readOnly && (
        <div
          className="line toolbar wrap"
          role="toolbar"
          aria-label="Форматирование"
        >
          <button
            aria-label="Полужирный"
            onClick={() => editor.chain().focus().toggleBold().run()}
          >
            <b>B</b>
          </button>
          <button
            aria-label="Курсив"
            onClick={() => editor.chain().focus().toggleItalic().run()}
          >
            <i>I</i>
          </button>
          <button
            onClick={() =>
              editor.chain().focus().toggleHeading({ level: 2 }).run()
            }
          >
            H2
          </button>
          <button
            onClick={() => editor.chain().focus().toggleBulletList().run()}
          >
            Список
          </button>
          <button
            onClick={() => editor.chain().focus().toggleOrderedList().run()}
          >
            1. Список
          </button>
          <button onClick={() => editor.chain().focus().toggleTaskList().run()}>
            + Задача
          </button>
        </div>
      )}
      <EditorContent editor={editor} />
    </>
  );
}

export function Find({
  root,
  close,
}: {
  root: RefObject<HTMLElement | null>;
  close: () => void;
}) {
  const [q, query] = useState("");
  const [index, set] = useState(0);
  const [count, total] = useState(0);
  useEffect(() => {
    const hits: Range[] = [];
    if (q && root.current) {
      const walk = document.createTreeWalker(
        root.current,
        NodeFilter.SHOW_TEXT,
      );
      for (let node = walk.nextNode(); node; node = walk.nextNode()) {
        if (!node.parentElement?.closest(".tiptap,.turnText")) continue;
        const text = node.textContent!.toLowerCase();
        for (
          let pos = text.indexOf(q.toLowerCase());
          pos >= 0;
          pos = text.indexOf(q.toLowerCase(), pos + q.length)
        ) {
          const range = document.createRange();
          range.setStart(node, pos);
          range.setEnd(node, pos + q.length);
          hits.push(range);
        }
      }
    }
    total(hits.length);
    const hit = hits[index];
    const parent = hit?.startContainer.parentElement;
    parent?.scrollIntoView({ block: "center" });
    if (hit && typeof CSS !== "undefined" && "highlights" in CSS)
      CSS.highlights.set("match", new Highlight(hit));
    else parent?.classList.add("match");
    return () => {
      parent?.classList.remove("match");
      if (typeof CSS !== "undefined" && "highlights" in CSS)
        CSS.highlights.delete("match");
    };
  }, [root, index, q]);
  const move = (d: number) => set(count ? (index + d + count) % count : 0);
  return (
    <div className="line find panel">
      <input
        aria-label="Найти в документе"
        autoFocus
        placeholder="Найти в документе"
        value={q}
        onChange={(e) => {
          query(e.target.value);
          set(0);
        }}
        onKeyDown={(e) => {
          if (e.key === "Enter") move(e.shiftKey ? -1 : 1);
        }}
      />
      <small>
        {count ? index + 1 : 0} из {count}
      </small>
      <button aria-label="Предыдущее" onClick={() => move(-1)}>
        <ArrowUp />
      </button>
      <button aria-label="Следующее" onClick={() => move(1)}>
        <ArrowDown />
      </button>
      <button aria-label="Закрыть поиск" onClick={close}>
        <X />
      </button>
    </div>
  );
}
