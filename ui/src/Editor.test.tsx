import { act, fireEvent, render, screen } from "@testing-library/react";
import { it, expect, vi } from "vitest";
import type { Editor as TipTap } from "@tiptap/react";
import { Editor } from "./components/Editor";

it.each(["- Первый", "1. Первый", "- [ ] Первый"])(
  "Enter продолжает список, Tab меняет уровень · %s",
  (text) => {
    const update = vi.fn();
    render(<Editor label="Текст" text={text} update={update} />);
    const root = screen.getByLabelText("Текст") as HTMLElement & {
      editor: TipTap;
    };
    const editor = root.editor;
    act(() => {
      editor.commands.setTextSelection(editor.state.doc.content.size - 3);
    });
    fireEvent.keyDown(root, { key: "Enter", code: "Enter", keyCode: 13 });
    expect(root.querySelectorAll("li")).toHaveLength(2);
    act(() => {
      editor.commands.insertContent("Второй");
    });
    fireEvent.keyDown(root, { key: "Tab", code: "Tab", keyCode: 9 });
    expect(root.querySelector("li li")).toHaveTextContent("Второй");
    fireEvent.keyDown(root, {
      key: "Tab",
      code: "Tab",
      keyCode: 9,
      shiftKey: true,
    });
    expect(root.querySelector("li li")).toBeNull();
    expect(update).toHaveBeenCalledWith(expect.stringContaining("Второй"));
  },
);
