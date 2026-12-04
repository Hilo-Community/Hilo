import { DEBUG_ICONS } from "../../theme/icons.js";
import { UI_STRINGS } from "../../ui/ui-strings.js";
import { type ConsoleLineKind, DebugConsole } from "./debug-console.js";
import { createDebugSection } from "./debug-section.js";
import {
  type DebugTarget,
  type ExceptionBreakpoints,
  ROOT_PACKAGE,
  type TargetChoice,
  npmScripts,
  resolveTarget,
  workspacePath,
} from "./debug-targets.js";
import { field, int, list, text } from "./debug-values.js";
import { VariableTree } from "./debug-variables.js";

export type { DebugTarget, ExceptionBreakpoints } from "./debug-targets.js";

/** One DAP event as the host forwards it (the body is untrusted adapter data). */
export interface DebugEventMessage {
  readonly role: "Launcher" | "Debuggee";
  readonly event: string;
  readonly body: unknown;
}

/** The requests the host accepts (`host_core::DebugCommand`). */
export type DebugCommandMessage =
  | { readonly Continue: { readonly thread_id: number } }
  | { readonly Next: { readonly thread_id: number } }
  | { readonly StepIn: { readonly thread_id: number } }
  | { readonly StepOut: { readonly thread_id: number } }
  | { readonly Pause: { readonly thread_id: number } }
  | "Threads"
  | { readonly StackTrace: { readonly thread_id: number } }
  | { readonly Scopes: { readonly frame_id: number } }
  | { readonly Variables: { readonly variables_reference: number } }
  | { readonly Evaluate: { readonly expression: string; readonly frame_id: number | null } }
  | {
      readonly SetVariable: {
        readonly variables_reference: number;
        readonly name: string;
        readonly value: string;
      };
    };

export interface DebugHost {
  /** Starts `target` with these breakpoints (workspace paths); events arrive in frames. */
  start(
    target: DebugTarget,
    breakpoints: ReadonlyArray<readonly [string, readonly number[]]>,
    exceptions: ExceptionBreakpoints,
    onEvents: (events: readonly DebugEventMessage[]) => void,
  ): Promise<void>;
  request(command: DebugCommandMessage): Promise<unknown>;
  setBreakpoints(path: string, lines: readonly number[]): Promise<void>;
  setExceptionBreakpoints(exceptions: ExceptionBreakpoints): Promise<void>;
  stop(): Promise<void>;
}

/** Where a paused program stands, as a workspace path and a 1-based line. */
export interface DebugLocation {
  readonly path: string;
  readonly line: number;
}

export interface DebugPanelContext {
  /** The file shown in the editor, if any (a workspace path). */
  currentFile(): string | null;
  /** Every breakpoint of the project, by workspace path. */
  breakpoints(): ReadonlyMap<string, readonly number[]>;
  /** Root of the project, to show workspace paths in the call stack. */
  projectPath(): string;
  /** Reads a workspace file (`package.json`, for its scripts). */
  readFile?(path: string): Promise<string>;
  /** Shows a workspace file at a line in the editor. */
  openLocation?(location: DebugLocation): void;
  /** Highlights where the program is paused, or clears it with null. */
  showExecutionLine?(location: DebugLocation | null): void;
  removeBreakpoint?(path: string, line: number): void;
  removeAllBreakpoints?(): void;
}

type DebugStatus = "idle" | "starting" | "running" | "paused" | "ended";

interface Row {
  /** Leading part (frame or variable name). */
  readonly name: string;
  /** Text between name and detail; kept so the row reads naturally as plain text. */
  readonly separator: string;
  /** Trailing part (location or value). */
  readonly detail: string;
  readonly title?: string;
}

interface Frame {
  readonly id: number | null;
  readonly name: string;
  /** In the workspace, or null (Node's internals, a dependency outside it…). */
  readonly location: DebugLocation | null;
  readonly shown: string;
}

/**
 * Debugging (`LOT-010`): a run bar choosing the current file or an npm script, floating step
 * controls, the paused frame's variables, watch expressions, the call stack, breakpoints
 * (pause on exceptions included) and a console. Lives in the sidebar's Debug section.
 */
export class DebugPanel {
  readonly element: HTMLElement;
  private readonly status: HTMLElement;
  private readonly stack: HTMLElement;
  private readonly variables: VariableTree;
  private readonly console: DebugConsole;
  private readonly watchList: HTMLElement;
  private readonly breakpointList: HTMLElement;
  private readonly target: HTMLButtonElement;
  private readonly targetLabel: HTMLElement;
  private readonly menu: HTMLElement;
  private readonly message: HTMLElement;
  private readonly toolbar: HTMLElement;
  private readonly session: HTMLElement;
  private readonly sessionName: HTMLElement;
  private readonly sessionBadge: HTMLElement;
  private readonly exceptionBoxes: Record<keyof ExceptionBreakpoints, HTMLInputElement>;
  private readonly buttons: Record<
    "start" | "continue" | "pause" | "next" | "stepIn" | "stepOut" | "restart" | "stop",
    HTMLButtonElement
  >;
  /** Where the floating toolbar was dragged to, relative to its home position. */
  private toolbarOffset = { x: 0, y: 0 };
  private state: DebugStatus = "idle";
  private threadId: number | null = null;
  private choice: TargetChoice = { kind: "currentFile" };
  /** What the running session was started with (its name in the call stack). */
  private sessionLabel = "";
  private exceptions: ExceptionBreakpoints = { caught: false, uncaught: false };
  private frames: Frame[] = [];
  private selectedFrame = 0;
  /** Watch expressions, evaluated in the selected frame on every stop. */
  private watches: string[] = [];
  private watchValues = new Map<string, string>();
  private frameId: number | null = null;
  /** Bumped on every start/stop: events of an earlier session are ignored. */
  private generation = 0;
  private readonly closeMenuOnOutsideClick = (event: MouseEvent) => {
    if (!this.menu.contains(event.target as Node) && !this.target.contains(event.target as Node)) {
      this.closeMenu();
    }
  };

  constructor(
    doc: Document,
    private readonly host: DebugHost,
    private readonly context: DebugPanelContext,
  ) {
    this.element = doc.createElement("section");
    this.element.className = "hilo-debug-panel";
    this.element.setAttribute("aria-label", UI_STRINGS.debugger.panel);

    const d = UI_STRINGS.debugger;
    const button = (
      parent: HTMLElement,
      kind: keyof typeof DEBUG_ICONS,
      label: string,
      shortcut: string,
      action: () => void,
      className = "hilo-debug-icon-button",
    ) => {
      const element = doc.createElement("button");
      element.type = "button";
      element.className = className;
      element.dataset.debugAction = kind;
      element.setAttribute("aria-label", label);
      element.title = shortcut ? `${label} (${shortcut})` : label;
      element.innerHTML = DEBUG_ICONS[kind];
      element.addEventListener("click", action);
      parent.append(element);
      return element;
    };

    // Run bar: [▶ | what to debug ⌄], the menu opening under it.
    const header = doc.createElement("div");
    header.className = "hilo-debug-header";
    const run = doc.createElement("div");
    run.className = "hilo-debug-run";
    const start = button(run, "start", d.start, "F5", () => void this.start(), "hilo-debug-play");
    this.target = doc.createElement("button");
    this.target.type = "button";
    this.target.className = "hilo-debug-target";
    this.target.setAttribute("aria-haspopup", "menu");
    this.target.setAttribute("aria-expanded", "false");
    this.target.title = d.chooseTarget;
    this.targetLabel = doc.createElement("span");
    this.targetLabel.className = "hilo-debug-target-label";
    const caret = doc.createElement("span");
    caret.className = "hilo-debug-target-caret";
    caret.innerHTML = DEBUG_ICONS.caret;
    this.target.append(this.targetLabel, caret);
    this.target.addEventListener("click", () =>
      this.menu.hidden ? void this.openMenu() : this.closeMenu(),
    );
    run.append(this.target);
    this.menu = doc.createElement("div");
    this.menu.className = "hilo-debug-menu";
    this.menu.setAttribute("role", "menu");
    this.menu.hidden = true;
    this.menu.addEventListener("keydown", (event) => this.onMenuKey(event));
    header.append(run, this.menu);

    // Errors and hints (no file, launch refused…).
    this.message = doc.createElement("div");
    this.message.className = "hilo-debug-message";
    this.status = doc.createElement("div");
    this.status.className = "hilo-debug-status";
    this.status.setAttribute("role", "status");
    this.status.textContent = d.idle;
    this.message.append(this.status);

    // Floating step controls while a program runs; dragged by the grip.
    this.toolbar = doc.createElement("div");
    this.toolbar.className = "hilo-debug-toolbar";
    this.toolbar.setAttribute("role", "toolbar");
    this.toolbar.setAttribute("aria-label", d.controls);
    const grip = doc.createElement("span");
    grip.className = "hilo-debug-grip";
    grip.innerHTML = DEBUG_ICONS.grip;
    this.toolbar.append(grip);
    this.makeDraggable(grip);
    const bar = this.toolbar;
    this.buttons = {
      start,
      continue: button(bar, "continue", d.continue, "F5", () => void this.step("Continue")),
      pause: button(bar, "pause", d.pause, "F6", () => void this.pause()),
      next: button(bar, "stepOver", d.stepOver, "F10", () => void this.step("Next")),
      stepIn: button(bar, "stepInto", d.stepInto, "F11", () => void this.step("StepIn")),
      stepOut: button(bar, "stepOut", d.stepOut, "Shift+F11", () => void this.step("StepOut")),
      restart: button(bar, "restart", d.restart, "", () => void this.restart()),
      stop: button(bar, "stop", d.stop, "Shift+F5", () => void this.stop()),
    };

    const listBox = (className: string, empty: string) => {
      const element = doc.createElement("div");
      element.className = className;
      element.dataset.empty = empty;
      element.setAttribute("role", "list");
      return element;
    };
    this.variables = new VariableTree(doc, (command) => this.host.request(command));
    this.watchList = listBox("hilo-debug-watch", d.noWatches);
    this.stack = listBox("hilo-debug-stack", d.noStack);
    this.breakpointList = listBox("hilo-debug-breakpoints", d.noBreakpoints);
    this.console = new DebugConsole(doc, (expression) => this.evaluate(expression));

    // Call stack: the running program, then its frames when paused.
    this.session = doc.createElement("div");
    this.session.className = "hilo-debug-session";
    const sessionIcon = doc.createElement("span");
    sessionIcon.className = "hilo-debug-session-icon";
    sessionIcon.innerHTML = DEBUG_ICONS.bug;
    this.sessionName = doc.createElement("span");
    this.sessionName.className = "hilo-debug-session-name";
    this.sessionBadge = doc.createElement("span");
    this.sessionBadge.className = "hilo-debug-session-badge";
    this.session.append(sessionIcon, this.sessionName, this.sessionBadge);
    const callStack = doc.createElement("div");
    callStack.append(this.session, this.stack);

    // Breakpoints: pausing on exceptions, then the project's line breakpoints.
    const exceptionBox = (key: keyof ExceptionBreakpoints, label: string) => {
      const row = doc.createElement("label");
      row.className = "hilo-debug-row hilo-debug-check";
      const box = doc.createElement("input");
      box.type = "checkbox";
      box.dataset.exception = key;
      box.addEventListener("change", () =>
        this.setExceptions({ ...this.exceptions, [key]: box.checked }),
      );
      const name = doc.createElement("span");
      name.textContent = label;
      row.append(box, name);
      return { row, box };
    };
    const caught = exceptionBox("caught", d.caughtExceptions);
    const uncaught = exceptionBox("uncaught", d.uncaughtExceptions);
    this.exceptionBoxes = { caught: caught.box, uncaught: uncaught.box };
    const breakpoints = doc.createElement("div");
    breakpoints.append(caught.row, uncaught.row, this.breakpointList);

    const removeAll = this.context.removeAllBreakpoints?.bind(this.context);
    this.element.append(
      header,
      this.message,
      createDebugSection(doc, d.variables, this.variables.element, [
        {
          label: d.collapseAll,
          icon: DEBUG_ICONS.collapse,
          run: () => this.variables.collapseAll(),
        },
      ]),
      createDebugSection(doc, d.watch, this.watchList, [
        { label: d.addWatch, icon: DEBUG_ICONS.add, run: () => this.editWatch() },
        { label: d.removeWatches, icon: DEBUG_ICONS.clearAll, run: () => this.setWatches([]) },
      ]),
      createDebugSection(doc, d.callStack, callStack),
      createDebugSection(
        doc,
        d.breakpoints,
        breakpoints,
        removeAll
          ? [{ label: d.removeBreakpoints, icon: DEBUG_ICONS.clearAll, run: removeAll }]
          : [],
      ),
      createDebugSection(doc, d.output, this.console.element, [
        { label: d.clearConsole, icon: DEBUG_ICONS.clear, run: () => this.console.clear() },
      ]),
      this.toolbar,
    );
    this.refresh();
  }

  getStatus(): DebugStatus {
    return this.state;
  }

  /** F5 starts or continues, Shift+F5 stops, F6 pauses, F10/F11/Shift+F11 step. True when handled. */
  handleKey(event: KeyboardEvent): boolean {
    const key = `${event.shiftKey ? "Shift+" : ""}${event.key}`;
    const actions: Record<string, () => unknown> = {
      F5: () => (this.state === "paused" ? this.step("Continue") : this.start()),
      "Shift+F5": () => this.stop(),
      F6: () => this.pause(),
      F10: () => this.step("Next"),
      F11: () => this.step("StepIn"),
      "Shift+F11": () => this.step("StepOut"),
    };
    const action = actions[key];
    if (!action) return false;
    if (key === "F6" && this.state !== "running") return false;
    if (["F10", "F11", "Shift+F11"].includes(key) && this.state !== "paused") return false;
    if (key === "Shift+F5" && !this.isActive()) return false;
    void action();
    return true;
  }

  async start(): Promise<void> {
    const target = resolveTarget(this.choice, this.context.currentFile());
    if (!target) {
      this.setStatus("idle", UI_STRINGS.debugger.noFile);
      return;
    }
    if (this.isActive()) await this.stop();
    const generation = ++this.generation;
    this.console.clear();
    this.threadId = null;
    this.sessionLabel = this.label(target);
    this.setStatus("starting", UI_STRINGS.debugger.starting(this.sessionLabel));
    try {
      await this.host.start(target, [...this.context.breakpoints()], this.exceptions, (events) => {
        if (generation === this.generation) this.onEvents(events);
      });
      if (generation === this.generation && this.state === "starting") {
        this.setStatus("running", UI_STRINGS.debugger.running);
      }
    } catch (error: unknown) {
      if (generation === this.generation) {
        this.setStatus("ended", error instanceof Error ? error.message : String(error));
      }
    }
  }

  async stop(): Promise<void> {
    this.generation += 1;
    this.threadId = null;
    this.clearPausedState();
    this.setStatus("ended", UI_STRINGS.debugger.stopped);
    await this.host.stop().catch(() => undefined);
  }

  /** The shown file or the project's breakpoints may have changed: redraw what depends on them. */
  refresh(): void {
    const current = this.context.currentFile();
    const label =
      this.choice.kind === "npmScript"
        ? UI_STRINGS.debugger.npmTarget(this.choice.script)
        : current
          ? (current.split("/").pop() ?? current)
          : UI_STRINGS.debugger.noTarget;
    this.targetLabel.textContent = label;
    this.target.dataset.empty = String(this.choice.kind === "currentFile" && !current);
    this.renderBreakpoints();
    this.render();
  }

  /** The editor's breakpoints of `path` changed: tell a running program. */
  breakpointsChanged(path: string, lines: readonly number[]): void {
    this.refresh();
    if (this.isActive()) void this.host.setBreakpoints(path, lines).catch(() => undefined);
  }

  destroy(): void {
    this.closeMenu();
  }

  private isActive(): boolean {
    return this.state === "running" || this.state === "paused" || this.state === "starting";
  }

  private label(target: DebugTarget): string {
    return target.kind === "npmScript"
      ? UI_STRINGS.debugger.npmTarget(target.script)
      : (target.path.split("/").pop() ?? target.path);
  }

  private async restart(): Promise<void> {
    await this.start();
  }

  private async step(kind: "Continue" | "Next" | "StepIn" | "StepOut"): Promise<void> {
    if (this.state !== "paused" || this.threadId === null) return;
    const thread_id = this.threadId;
    const command = { [kind]: { thread_id } } as DebugCommandMessage;
    await this.host.request(command).catch((error: unknown) => {
      this.setStatus(this.state, error instanceof Error ? error.message : String(error));
    });
  }

  private async pause(): Promise<void> {
    if (this.state !== "running" || this.threadId === null) return;
    const thread_id = this.threadId;
    await this.host.request({ Pause: { thread_id } }).catch((error: unknown) => {
      this.setStatus(this.state, error instanceof Error ? error.message : String(error));
    });
  }

  private setExceptions(exceptions: ExceptionBreakpoints): void {
    this.exceptions = exceptions;
    if (this.isActive()) void this.host.setExceptionBreakpoints(exceptions).catch(() => undefined);
  }

  /** Evaluates in the selected frame when paused, else in the program's global scope. */
  private async evaluate(expression: string): Promise<string> {
    if (!this.isActive()) throw new Error(UI_STRINGS.debugger.consoleNeedsSession);
    const answer = await this.host.request({
      Evaluate: { expression, frame_id: this.state === "paused" ? this.frameId : null },
    });
    return text(field(answer, "result"));
  }

  // ── What to debug ────────────────────────────────────────────────────────────────

  private async openMenu(): Promise<void> {
    const doc = this.menu.ownerDocument;
    const d = UI_STRINGS.debugger;
    const item = (label: string, detail: string, choice: TargetChoice) => {
      const element = doc.createElement("button");
      element.type = "button";
      element.className = "hilo-debug-menu-item";
      element.setAttribute("role", "menuitemradio");
      const selected =
        choice.kind === this.choice.kind &&
        (choice.kind === "currentFile" ||
          (this.choice.kind === "npmScript" && this.choice.script === choice.script));
      element.setAttribute("aria-checked", String(selected));
      const name = doc.createElement("span");
      name.className = "hilo-debug-menu-label";
      name.textContent = label;
      const hint = doc.createElement("span");
      hint.className = "hilo-debug-menu-detail";
      hint.textContent = detail;
      element.append(name, hint);
      element.addEventListener("click", () => {
        this.choice = choice;
        this.closeMenu();
        this.refresh();
        this.target.focus();
      });
      return element;
    };
    const current = this.context.currentFile();
    const heading = doc.createElement("div");
    heading.className = "hilo-debug-menu-heading";
    heading.textContent = d.npmScripts;
    this.menu.replaceChildren(
      item(d.currentFile, current?.split("/").pop() ?? d.noTarget, { kind: "currentFile" }),
      heading,
    );
    this.menu.hidden = false;
    this.target.setAttribute("aria-expanded", "true");
    doc.addEventListener("mousedown", this.closeMenuOnOutsideClick, true);
    (this.menu.querySelector("[aria-checked='true']") as HTMLElement | null)?.focus();

    let scripts: string[] = [];
    try {
      scripts = npmScripts((await this.context.readFile?.(ROOT_PACKAGE)) ?? "");
    } catch {
      // No package.json: only the current file can be debugged.
    }
    if (this.menu.hidden) return;
    if (scripts.length === 0) {
      const empty = doc.createElement("div");
      empty.className = "hilo-debug-menu-empty";
      empty.textContent = d.noScripts;
      this.menu.append(empty);
    }
    for (const script of scripts) {
      this.menu.append(item(script, `npm run ${script}`, { kind: "npmScript", script }));
    }
  }

  private closeMenu(): void {
    if (this.menu.hidden) return;
    this.menu.hidden = true;
    this.target.setAttribute("aria-expanded", "false");
    this.menu.ownerDocument.removeEventListener("mousedown", this.closeMenuOnOutsideClick, true);
  }

  private onMenuKey(event: KeyboardEvent): void {
    event.stopPropagation();
    const items = [...this.menu.querySelectorAll<HTMLElement>(".hilo-debug-menu-item")];
    const index = items.indexOf(event.target as HTMLElement);
    if (event.key === "Escape") {
      this.closeMenu();
      this.target.focus();
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const next =
        items[(index + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length];
      next?.focus();
    }
  }

  /** Drags the floating toolbar by its grip; the position is kept for later sessions. */
  private makeDraggable(grip: HTMLElement): void {
    grip.addEventListener("pointerdown", (event) => {
      event.preventDefault();
      const origin = {
        x: event.clientX - this.toolbarOffset.x,
        y: event.clientY - this.toolbarOffset.y,
      };
      grip.setPointerCapture?.(event.pointerId);
      const move = (moved: PointerEvent) => {
        this.toolbarOffset = { x: moved.clientX - origin.x, y: moved.clientY - origin.y };
        this.toolbar.style.translate = `${this.toolbarOffset.x}px ${this.toolbarOffset.y}px`;
      };
      const end = () => {
        grip.removeEventListener("pointermove", move);
        grip.removeEventListener("pointerup", end);
        grip.removeEventListener("pointercancel", end);
      };
      grip.addEventListener("pointermove", move);
      grip.addEventListener("pointerup", end);
      grip.addEventListener("pointercancel", end);
    });
  }

  // ── Events ───────────────────────────────────────────────────────────────────────

  private onEvents(events: readonly DebugEventMessage[]): void {
    for (const { role, event, body } of events) {
      const output = field(body, "output");
      if (event === "output" && typeof output === "string") {
        const category = field(body, "category");
        // The adapter's own telemetry is not program output.
        if (category === "telemetry") continue;
        const kind: ConsoleLineKind =
          category === "stderr" ? "stderr" : category === "console" ? "console" : "stdout";
        this.console.append(output, kind);
      } else if (event === "launchFailed") {
        this.clearPausedState();
        this.setStatus("ended", text(field(body, "message"), UI_STRINGS.debugger.failed));
      } else if (role === "Debuggee" && event === "stopped") {
        this.threadId = int(field(body, "threadId")) ?? this.threadId;
        this.setStatus("paused", UI_STRINGS.debugger.paused(text(field(body, "reason"))));
        void this.refreshPausedState(this.generation);
      } else if (role === "Debuggee" && event === "continued") {
        this.clearPausedState();
        this.setStatus("running", UI_STRINGS.debugger.running);
      } else if (event === "terminated" && this.state !== "ended") {
        // A script's processes end one by one; the session ends with the launcher.
        this.clearPausedState();
        if (role === "Launcher") this.setStatus("ended", UI_STRINGS.debugger.ended);
        else if (this.state === "paused") this.setStatus("running", UI_STRINGS.debugger.running);
      } else if (role === "Debuggee" && event === "thread" && field(body, "reason") === "started") {
        this.threadId ??= int(field(body, "threadId"));
      }
    }
    this.render();
  }

  private clearPausedState(): void {
    this.frames = [];
    this.frameId = null;
    this.watchValues.clear();
    this.renderWatches();
    this.renderStack();
    this.variables.clear();
    this.context.showExecutionLine?.(null);
  }

  private async refreshPausedState(generation: number): Promise<void> {
    if (this.threadId === null) return;
    try {
      const stack = await this.host.request({ StackTrace: { thread_id: this.threadId } });
      if (generation !== this.generation || this.state !== "paused") return;
      const root = this.context.projectPath();
      this.frames = list(field(stack, "stackFrames")).map((frame) => {
        const source = field(frame, "source");
        const path = text(field(source, "path"));
        const relative = workspacePath(path, root);
        const line = int(field(frame, "line"));
        const name = text(field(source, "name"), path.split("/").pop() ?? "");
        return {
          id: int(field(frame, "id")),
          name: text(field(frame, "name"), "?"),
          location: relative && line !== null ? { path: relative, line } : null,
          shown: `${relative ?? (name || UI_STRINGS.debugger.noSource)}:${line ?? "?"}`,
        };
      });
      // The first frame of the workspace: the program's own code, not Node's internals.
      const own = this.frames.findIndex((frame) => frame.location !== null);
      await this.selectFrame(Math.max(own, 0), generation, true);
    } catch {
      // The program moved on (or ended) while we were asking.
    }
  }

  private async selectFrame(index: number, generation: number, reveal: boolean): Promise<void> {
    const frame = this.frames[index];
    this.selectedFrame = index;
    this.frameId = frame?.id ?? null;
    this.renderStack();
    if (!frame) return;
    if (frame.location) {
      if (reveal) this.context.openLocation?.(frame.location);
      this.context.showExecutionLine?.(frame.location);
    }
    void this.evaluateWatches(generation);
    if (frame.id === null) {
      this.variables.clear();
      return;
    }
    try {
      await this.variables.show(frame.id);
    } catch {
      // The program moved on while we were asking.
    }
  }

  // ── Rendering ────────────────────────────────────────────────────────────────────

  private renderStack(): void {
    const doc = this.stack.ownerDocument;
    this.stack.replaceChildren(
      ...this.frames.map((frame, index) => {
        const row = this.rowElement(doc, {
          name: frame.name,
          separator: "  ",
          detail: frame.shown,
          title: frame.location ? `${frame.location.path}:${frame.location.line}` : frame.shown,
        });
        row.classList.add("hilo-debug-frame");
        row.tabIndex = 0;
        row.dataset.selected = String(index === this.selectedFrame);
        row.dataset.external = String(frame.location === null);
        const select = () => void this.selectFrame(index, this.generation, true);
        row.addEventListener("click", select);
        row.addEventListener("keydown", (event) => {
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            select();
          }
        });
        return row;
      }),
    );
  }

  private renderBreakpoints(): void {
    const doc = this.breakpointList.ownerDocument;
    const rows: HTMLElement[] = [];
    const entries = [...this.context.breakpoints()].sort(([a], [b]) => a.localeCompare(b));
    for (const [path, lines] of entries) {
      for (const line of lines) {
        const where = `${path}:${line}`;
        const row = this.rowElement(doc, {
          name: path.split("/").pop() ?? path,
          separator: "  ",
          detail: String(line),
          title: where,
        });
        row.classList.add("hilo-debug-breakpoint");
        const dot = doc.createElement("span");
        dot.className = "hilo-debug-breakpoint-dot";
        row.prepend(dot);
        const open = this.context.openLocation?.bind(this.context);
        if (open) {
          row.tabIndex = 0;
          row.addEventListener("click", () => open({ path, line }));
          row.addEventListener("keydown", (event) => {
            if (event.key === "Enter") open({ path, line });
          });
        }
        const remove = this.context.removeBreakpoint?.bind(this.context);
        if (remove) {
          row.append(
            this.removeButton(doc, UI_STRINGS.debugger.removeBreakpoint(where), () =>
              remove(path, line),
            ),
          );
        }
        rows.push(row);
      }
    }
    this.breakpointList.replaceChildren(...rows);
    this.exceptionBoxes.caught.checked = this.exceptions.caught;
    this.exceptionBoxes.uncaught.checked = this.exceptions.uncaught;
  }

  private rowElement(doc: Document, row: Row): HTMLElement {
    const element = doc.createElement("div");
    element.className = "hilo-debug-row";
    element.setAttribute("role", "listitem");
    const name = doc.createElement("span");
    name.className = "hilo-debug-row-name";
    name.textContent = row.name;
    const separator = doc.createElement("span");
    separator.className = "hilo-debug-row-separator";
    separator.textContent = row.separator;
    const detail = doc.createElement("span");
    detail.className = "hilo-debug-row-detail";
    detail.textContent = row.detail;
    element.append(name, separator, detail);
    element.title = row.title || `${row.name}${row.separator}${row.detail}`;
    return element;
  }

  private removeButton(doc: Document, label: string, action: () => void): HTMLButtonElement {
    const remove = doc.createElement("button");
    remove.type = "button";
    remove.className = "hilo-debug-row-remove";
    remove.setAttribute("aria-label", label);
    remove.title = label;
    remove.innerHTML = DEBUG_ICONS.close;
    remove.addEventListener("click", (event) => {
      event.stopPropagation();
      action();
    });
    return remove;
  }

  // ── Watch ────────────────────────────────────────────────────────────────────────

  /** Opens an input at the end of the Watch list; Enter adds the expression. */
  private editWatch(): void {
    const doc = this.watchList.ownerDocument;
    const existing = this.watchList.querySelector<HTMLInputElement>(".hilo-debug-watch-input");
    if (existing) {
      existing.focus();
      return;
    }
    const input = doc.createElement("input");
    input.className = "hilo-debug-watch-input";
    input.type = "text";
    input.spellcheck = false;
    input.placeholder = UI_STRINGS.debugger.watchPlaceholder;
    input.setAttribute("aria-label", UI_STRINGS.debugger.addWatch);
    let done = false;
    const finish = (commit: boolean) => {
      if (done) return;
      done = true;
      const expression = input.value.trim();
      input.remove();
      if (commit && expression && !this.watches.includes(expression)) {
        this.setWatches([...this.watches, expression]);
      } else {
        this.renderWatches();
      }
    };
    input.addEventListener("keydown", (event) => {
      event.stopPropagation();
      if (event.key === "Enter") finish(true);
      else if (event.key === "Escape") finish(false);
    });
    input.addEventListener("blur", () => finish(true));
    this.watchList.append(input);
    input.focus();
  }

  private setWatches(watches: string[]): void {
    this.watches = watches;
    for (const key of [...this.watchValues.keys()]) {
      if (!watches.includes(key)) this.watchValues.delete(key);
    }
    this.renderWatches();
    if (this.state === "paused") void this.evaluateWatches(this.generation);
  }

  private async evaluateWatches(generation: number): Promise<void> {
    const frameId = this.frameId;
    for (const expression of this.watches) {
      let value: string;
      try {
        const result = await this.host.request({ Evaluate: { expression, frame_id: frameId } });
        value = text(field(result, "result"));
      } catch (error: unknown) {
        value = error instanceof Error ? error.message : String(error);
      }
      if (generation !== this.generation || this.state !== "paused" || frameId !== this.frameId) {
        return;
      }
      this.watchValues.set(expression, value);
      this.renderWatches();
    }
  }

  private renderWatches(): void {
    const doc = this.watchList.ownerDocument;
    const input = this.watchList.querySelector(".hilo-debug-watch-input");
    const rows = this.watches.map((expression) => {
      const value = this.watchValues.get(expression);
      const row = this.rowElement(doc, {
        name: expression,
        separator: ": ",
        detail: value ?? UI_STRINGS.debugger.watchUnavailable,
      });
      row.dataset.pending = String(value === undefined);
      row.append(
        this.removeButton(doc, UI_STRINGS.debugger.removeWatch(expression), () =>
          this.setWatches(this.watches.filter((watch) => watch !== expression)),
        ),
      );
      return row;
    });
    this.watchList.replaceChildren(...rows, ...(input ? [input] : []));
  }

  private setStatus(state: DebugStatus, text: string): void {
    this.state = state;
    this.status.textContent = text;
    this.render();
  }

  private render(): void {
    const paused = this.state === "paused";
    const active = this.isActive();
    this.element.dataset.debugState = this.state;
    const d = UI_STRINGS.debugger;
    const text = this.status.textContent ?? "";
    // The badge says running/paused; only other messages get their own line.
    this.message.hidden =
      text === d.idle ||
      text === d.running ||
      text === d.stopped ||
      text === d.ended ||
      this.state === "starting" ||
      (paused && text.startsWith(d.paused("")));
    this.toolbar.hidden = !active;
    this.session.hidden = !active;
    this.sessionName.textContent = this.sessionLabel;
    this.sessionBadge.textContent = paused
      ? d.pausedBadge
      : this.state === "starting"
        ? d.startingBadge
        : d.runningBadge;
    this.buttons.continue.hidden = !paused;
    this.buttons.pause.hidden = paused;
    this.buttons.pause.disabled = this.state !== "running" || this.threadId === null;
    this.buttons.restart.disabled = !active;
    this.buttons.continue.disabled = !paused;
    this.buttons.next.disabled = !paused;
    this.buttons.stepIn.disabled = !paused;
    this.buttons.stepOut.disabled = !paused;
    this.buttons.stop.disabled = !active;
  }
}
