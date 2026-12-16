// @vitest-environment happy-dom
import { HiloEditorView, InMemoryBinaryHostBridge } from "@hilo/editor-cm6";
import { afterEach, describe, expect, it } from "vitest";
import type { Inspector } from "../../../src/cockpit/inspector/inspector.js";
import {
  CockpitDomController,
  type DebugCommandMessage,
  type DebugEventMessage,
  type DebugHost,
  type DebugTarget,
  type ExceptionBreakpoints,
  createCockpitStoreBundle,
} from "../../../src/index.js";

const cleanups: Array<() => void> = [];
afterEach(() => {
  for (const cleanup of cleanups.splice(0)) cleanup();
});
const settle = async (times = 3) => {
  for (let i = 0; i < times; i += 1) await new Promise((resolve) => setTimeout(resolve, 0));
};

const FILES: Record<string, string> = {
  "src/app.js": "function add(a, b) {\n  const sum = a + b;\n  return sum;\n}\nadd(40, 2);\n",
  "src/other.js": "x();\n",
  "package.json": JSON.stringify({
    scripts: { dev: "node src/app.js", "--inspect": "nope", test: 3 },
  }),
};

function setup() {
  const root = document.createElement("div");
  document.body.appendChild(root);
  const stores = createCockpitStoreBundle();
  stores.setProjectPath("/work/app");
  const started: Array<{
    target: DebugTarget;
    breakpoints: Array<[string, number[]]>;
    exceptions: ExceptionBreakpoints;
  }> = [];
  const requests: DebugCommandMessage[] = [];
  const updates: Array<[string, readonly number[]]> = [];
  const exceptionUpdates: ExceptionBreakpoints[] = [];
  let emit: (events: readonly DebugEventMessage[]) => void = () => undefined;
  let stops = 0;
  const host: DebugHost = {
    start: async (target, breakpoints, exceptions, onEvents) => {
      started.push({
        target,
        breakpoints: breakpoints.map(([p, l]) => [p, [...l]]),
        exceptions,
      });
      emit = onEvents;
    },
    request: async (command) => {
      requests.push(command);
      if (typeof command !== "object") return {};
      if ("StackTrace" in command) {
        return {
          stackFrames: [
            { id: 6, name: "processTicks", line: 9, source: { name: "node:internal/x" } },
            { id: 7, name: "add", line: 3, source: { path: "/work/app/src/app.js" } },
          ],
        };
      }
      if ("Scopes" in command) {
        return {
          scopes: [
            { name: "Local", variablesReference: 11, expensive: false },
            { name: "Global", variablesReference: 12, expensive: true },
          ],
        };
      }
      if ("Variables" in command) {
        const reference = command.Variables.variables_reference;
        if (reference === 11) {
          return {
            variables: [
              { name: "a", value: "40", variablesReference: 0 },
              { name: "b", value: "2", variablesReference: 0 },
              { name: "point", value: "{x: 1}", variablesReference: 13 },
            ],
          };
        }
        if (reference === 13) return { variables: [{ name: "x", value: "1" }] };
        return { variables: [] };
      }
      if ("Evaluate" in command) return { result: `=${command.Evaluate.expression}` };
      if ("SetVariable" in command) return { value: command.SetVariable.value };
      return {};
    },
    setBreakpoints: async (path, lines) => {
      updates.push([path, lines]);
    },
    setExceptionBreakpoints: async (exceptions) => {
      exceptionUpdates.push(exceptions);
    },
    stop: async () => {
      stops += 1;
    },
  };
  const editorView = new HiloEditorView({
    initialDocumentId: "src/app.js",
    initialContent: "",
    ipcChannel: new InMemoryBinaryHostBridge(),
  });
  const controller = new CockpitDomController({
    rootContainer: root,
    stores,
    editorView,
    debugHost: host,
    readWorkspaceFile: async (path) => {
      const content = FILES[path];
      if (content === undefined) throw new Error(`no ${path}`);
      return content;
    },
  });
  cleanups.push(() => {
    controller.destroy();
    editorView.destroy();
    root.remove();
  });
  const inspector = (controller as unknown as { inspector: Inspector }).inspector;
  const key = (key: string, shiftKey = false) =>
    document.dispatchEvent(new KeyboardEvent("keydown", { key, shiftKey, bubbles: true }));
  const panel = () => root.querySelector<HTMLElement>(".hilo-debug-panel") as HTMLElement;
  const q = <T extends HTMLElement = HTMLElement>(selector: string) =>
    panel().querySelector<T>(selector) as T;
  const qa = (selector: string) => [...panel().querySelectorAll<HTMLElement>(selector)];
  const rows = (selector: string) =>
    qa(`${selector} .hilo-debug-row`).map((row) => row.textContent);
  const stopAt = async (threadId = 4) => {
    emit([{ role: "Debuggee", event: "stopped", body: { reason: "breakpoint", threadId } }]);
    await settle(6);
  };
  return {
    controller,
    editorView,
    inspector,
    started,
    requests,
    updates,
    exceptionUpdates,
    key,
    panel,
    q,
    qa,
    rows,
    stopAt,
    emit: (e: DebugEventMessage[]) => emit(e),
    stops: () => stops,
  };
}

async function debugging() {
  const t = setup();
  await t.inspector.openFile("src/app.js");
  await settle();
  t.key("F5");
  await settle();
  return t;
}

describe("JavaScript debugger panel", () => {
  it("F5 debugs the shown file with every breakpoint of the project", async () => {
    const t = setup();
    await t.inspector.openFile("src/app.js");
    await settle();
    t.editorView.setBreakpointLines([3]);
    await t.inspector.openFile("src/other.js");
    await settle();
    t.editorView.setBreakpointLines([1]);
    await t.inspector.openFile("src/app.js");
    await settle();
    // Each file got its own breakpoints back.
    expect(t.editorView.getBreakpointLines()).toEqual([3]);
    t.key("F5");
    await settle();
    expect(t.started).toEqual([
      {
        target: { kind: "file", path: "src/app.js" },
        breakpoints: [
          ["src/app.js", [3]],
          ["src/other.js", [1]],
        ],
        exceptions: { caught: false, uncaught: false },
      },
    ]);
    expect(t.q(".hilo-debug-session-name").textContent).toBe("app.js");
  });

  it("a stop shows the program's own frame, its line in the editor and its variables", async () => {
    const t = await debugging();
    await t.stopAt();
    expect(t.panel().dataset.debugState).toBe("paused");
    expect(t.rows(".hilo-debug-stack")).toEqual([
      "processTicks  node:internal/x:9",
      "add  src/app.js:3",
    ]);
    // Node's internal frame is skipped: the program's own frame is selected and shown.
    expect(t.qa(".hilo-debug-frame").map((row) => row.dataset.selected)).toEqual(["false", "true"]);
    expect(t.editorView.getExecutionLine()).toBe(3);
    expect(t.requests).toContainEqual({ Scopes: { frame_id: 7 } });
    // Local is open, Global (expensive) is not fetched until opened.
    expect(t.rows(".hilo-debug-variables")).toEqual([
      "Local",
      "a: 40",
      "b: 2",
      "point: {x: 1}",
      "Global",
    ]);
    expect(t.requests).not.toContainEqual({ Variables: { variables_reference: 12 } });

    const point = t.qa(".hilo-debug-tree-row").find((row) => row.textContent?.startsWith("point"));
    point?.click();
    await settle();
    expect(t.rows(".hilo-debug-variables")).toContain("x: 1");

    t.key("F10");
    expect(t.requests.at(-1)).toEqual({ Next: { thread_id: 4 } });
    t.emit([{ role: "Debuggee", event: "continued", body: { threadId: 4 } }]);
    expect(t.q(".hilo-debug-variables").textContent).toBe("");
    expect(t.editorView.getExecutionLine()).toBeNull();

    // An object opened stays open at the next stop.
    await t.stopAt();
    expect(t.rows(".hilo-debug-variables")).toContain("x: 1");

    t.key("F5", true);
    await settle();
    expect(t.stops()).toBe(1);
    expect(t.panel().dataset.debugState).toBe("ended");
  });

  it("a value can be set from the variables", async () => {
    const t = await debugging();
    await t.stopAt();
    const value = t.qa(".hilo-debug-value").find((element) => element.textContent === "40");
    value?.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }));
    const input = t.q<HTMLInputElement>(".hilo-debug-inline-input");
    input.value = "41";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await settle();
    expect(t.requests.at(-1)).toEqual({
      SetVariable: { variables_reference: 11, name: "a", value: "41" },
    });
    expect(value?.textContent).toBe("41");
  });

  it("output and console: program output, then expressions evaluated in the paused frame", async () => {
    const t = await debugging();
    t.emit([
      { role: "Debuggee", event: "output", body: { category: "stdout", output: "héllo 𝄞 42\n" } },
      { role: "Debuggee", event: "output", body: { category: "stderr", output: "oops\n" } },
      { role: "Launcher", event: "output", body: { category: "telemetry", output: "js-debug" } },
    ]);
    expect(t.q(".hilo-debug-output").textContent).toBe("héllo 𝄞 42\noops");
    expect(t.qa(".hilo-debug-line").map((line) => line.dataset.kind)).toEqual(["stdout", "stderr"]);

    await t.stopAt();
    const input = t.q<HTMLInputElement>(".hilo-debug-console-input");
    input.value = "a + b";
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    await settle();
    expect(t.requests.at(-1)).toEqual({ Evaluate: { expression: "a + b", frame_id: 7 } });
    expect(t.q(".hilo-debug-output").textContent).toBe("héllo 𝄞 42\noops\na + b\n=a + b");
    // ↑ brings the last expression back.
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true }));
    expect(input.value).toBe("a + b");
  });

  it("the run bar can debug an npm script of package.json instead of the file", async () => {
    const t = setup();
    await t.inspector.openFile("src/app.js");
    await settle();
    t.q<HTMLButtonElement>(".hilo-debug-target").click();
    await settle();
    const items = t.qa(".hilo-debug-menu-item");
    // `--inspect` would be an npm option and `test` is not a command: neither is offered.
    expect(items.map((item) => item.querySelector(".hilo-debug-menu-label")?.textContent)).toEqual([
      "Current file",
      "dev",
    ]);
    items[1]?.click();
    expect(t.q(".hilo-debug-target").textContent).toBe("npm run dev");
    expect(t.q(".hilo-debug-menu").hidden).toBe(true);
    t.key("F5");
    await settle();
    expect(t.started.at(-1)?.target).toEqual({
      kind: "npmScript",
      package: "package.json",
      script: "dev",
    });
    expect(t.q(".hilo-debug-session-name").textContent).toBe("npm run dev");
  });

  it("pausing on exceptions is sent at start and when changed while running", async () => {
    const t = setup();
    await t.inspector.openFile("src/app.js");
    await settle();
    const box = (kind: string) => t.q<HTMLInputElement>(`[data-exception="${kind}"]`);
    box("uncaught").click();
    expect(t.exceptionUpdates).toEqual([]); // nothing runs yet
    t.key("F5");
    await settle();
    expect(t.started.at(-1)?.exceptions).toEqual({ caught: false, uncaught: true });
    box("caught").click();
    expect(t.exceptionUpdates).toEqual([{ caught: true, uncaught: true }]);
  });

  it("breakpoints are listed, open their line and can be removed", async () => {
    const t = setup();
    await t.inspector.openFile("src/other.js");
    await settle();
    t.editorView.setBreakpointLines([1]);
    await t.inspector.openFile("src/app.js");
    await settle();
    t.editorView.setBreakpointLines([2, 3]);
    expect(t.rows(".hilo-debug-breakpoints")).toEqual(["app.js  2", "app.js  3", "other.js  1"]);

    t.key("F5");
    await settle();
    // The shown file's breakpoint: removed in the editor, sent to the program.
    t.qa(".hilo-debug-breakpoint")[0]
      ?.querySelector<HTMLElement>(".hilo-debug-row-remove")
      ?.click();
    expect(t.editorView.getBreakpointLines()).toEqual([3]);
    expect(t.updates.at(-1)).toEqual(["src/app.js", [3]]);
    // Another file's breakpoint is removed without opening it.
    t.qa(".hilo-debug-breakpoint")[1]
      ?.querySelector<HTMLElement>(".hilo-debug-row-remove")
      ?.click();
    expect(t.updates.at(-1)).toEqual(["src/other.js", []]);
    expect(t.rows(".hilo-debug-breakpoints")).toEqual(["app.js  3"]);

    // Clicking a breakpoint shows its file at that line.
    await t.inspector.openFile("src/other.js");
    await settle();
    t.qa(".hilo-debug-breakpoint")[0]?.click();
    await settle();
    expect(t.editorView.getStoreSnapshot().documentId).toBe("src/app.js");
    const cm = t.editorView.getEditorView();
    expect(cm.state.doc.lineAt(cm.state.selection.main.head).number).toBe(3);
  });

  it("a script's child process ending does not end the session; the launcher's does", async () => {
    const t = await debugging();
    await t.stopAt();
    t.emit([{ role: "Debuggee", event: "terminated", body: {} }]);
    expect(t.panel().dataset.debugState).toBe("running");
    t.emit([{ role: "Launcher", event: "terminated", body: {} }]);
    expect(t.panel().dataset.debugState).toBe("ended");
  });

  it("breakpoints changed while running reach the program; untrusted refusals are shown", async () => {
    const t = await debugging();
    t.editorView.setBreakpointLines([2]);
    expect(t.updates).toEqual([["src/app.js", [2]]]);

    // A malformed adapter payload is ignored rather than breaking the panel.
    t.emit([{ role: "Debuggee", event: "stopped", body: "garbage" }]);
    await settle();
    expect(t.panel().dataset.debugState).toBe("paused");
    t.emit([
      { role: "Launcher", event: "launchFailed", body: { message: "workspace is not trusted" } },
    ]);
    expect(t.q(".hilo-debug-status").textContent).toBe("workspace is not trusted");
    expect(t.q(".hilo-debug-message").hidden).toBe(false);
  });
});
