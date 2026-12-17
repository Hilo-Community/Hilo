import { nextSnippetField } from "@codemirror/autocomplete";
// @vitest-environment happy-dom
import { runScopeHandlers } from "@codemirror/view";
import { expect, it } from "vitest";
import { HiloEditorView, InMemoryBinaryHostBridge } from "../src/index.js";

function mount() {
  const editor = new HiloEditorView({
    initialDocumentId: "a.ts",
    initialContent: "value",
    ipcChannel: new InMemoryBinaryHostBridge(),
  });
  editor.mount(document.createElement("div"));
  return editor;
}

it("executes supported shortcuts and lets unknown commands pass through", async () => {
  const editor = mount();
  editor.setKeymapPreset("JetBrains", [
    { rawKey: "F8", cm6Key: "F8", command: "unknown.external" },
    { rawKey: "F7", cm6Key: "F7", command: "editor.action.copyLinesDownAction" },
  ]);
  const key = (key: string) =>
    runScopeHandlers(editor.getEditorView(), new KeyboardEvent("keydown", { key }), "editor");
  expect(key("F8")).toBe(false);
  expect(key("F7")).toBe(true);
  await editor.waitForDocumentSync();
  expect(editor.getDocumentText()).toBe("value\nvalue");
  editor.destroy();
});

it("selects snippet fields in order and ends at the final stop", () => {
  const editor = mount();
  const cm = editor.getEditorView();
  cm.dispatch({ selection: { anchor: 0, head: 5 } });
  editor.applyDeclarativeVsixBundle({
    extensionId: "local",
    displayName: "Demo",
    version: "1",
    themes: [],
    iconThemes: [],
    keybindings: [],
    imperativeEntrypointQuarantined: false,
    executedJsEntrypoints: 0,
    snippets: [
      {
        language: "typescript",
        name: "test",
        prefix: "test",
        body: ["let ${1:name} = ${2:42};$0"],
      },
    ],
  });
  expect(editor.expandSnippetByPrefix("test")).toBe(true);
  const selected = () =>
    cm.state.sliceDoc(cm.state.selection.main.from, cm.state.selection.main.to);
  expect(selected()).toBe("name");
  expect(nextSnippetField(cm)).toBe(true);
  expect(selected()).toBe("42");
  expect(nextSnippetField(cm)).toBe(true);
  expect(cm.state.selection.main.head).toBe(cm.state.doc.length);
  editor.destroy();
});

it("restores normal editing after a large document of the same language", () => {
  const editor = mount();
  const cm = editor.getEditorView();
  editor.switchDocument("long.ts", "a\n".repeat(50000));
  expect(cm.dom.querySelector(".hilo-large-file")).not.toBeNull();
  editor.switchDocument("small.ts", "let i = 0;");
  expect(cm.dom.querySelector(".hilo-large-file")).toBeNull();
  expect(editor.getEditorView()).toBe(cm);
  editor.destroy();
});

it("switches Vim modes without remounting or swallowing insert-mode input", async () => {
  const editor = mount();
  const cm = editor.getEditorView();
  const key = (key: string) =>
    runScopeHandlers(cm, new KeyboardEvent("keydown", { key }), "editor");
  editor.setKeymapPreset("Vim");
  expect(key("l")).toBe(true);
  expect(cm.state.selection.main.head).toBe(1);
  key("v");
  key("l");
  key("d");
  expect(cm.state.doc.toString()).toBe("vlue");
  key("i");
  expect(key("x")).toBe(false);
  key("Escape");
  key("0");
  key("x");
  await editor.waitForDocumentSync();
  expect(editor.getDocumentText()).toBe("lue");
  editor.setKeymapPreset("VsCode");
  expect(key("x")).toBe(false);
  expect(cm.dom.querySelector(".hilo-vim-mode")).toBeNull();
  expect(editor.getEditorView()).toBe(cm);
  editor.destroy();
});
