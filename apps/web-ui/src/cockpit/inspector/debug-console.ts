import { UI_STRINGS } from "../../ui/ui-strings.js";

const MAX_OUTPUT_LINES = 2_000;
const MAX_HISTORY = 100;

/** How a line is shown: program output, its errors, an evaluated expression or its result. */
export type ConsoleLineKind = "stdout" | "stderr" | "console" | "input" | "result" | "error";

/**
 * The program's output and a REPL under it: Enter evaluates the expression (in the selected
 * frame when paused), ↑/↓ walk the history.
 */
export class DebugConsole {
  /** Holds the output and the input. */
  readonly element: HTMLElement;
  /** The output lines (a `<pre>`; its text is the output, one line per line). */
  readonly output: HTMLElement;
  private readonly input: HTMLInputElement;
  private lines = 0;
  private history: string[] = [];
  private historyIndex = 0;

  constructor(
    doc: Document,
    private readonly evaluate: (expression: string) => Promise<string>,
  ) {
    this.element = doc.createElement("div");
    this.element.className = "hilo-debug-console";
    this.output = doc.createElement("pre");
    this.output.className = "hilo-debug-output";
    this.output.dataset.empty = UI_STRINGS.debugger.noOutput;
    this.output.setAttribute("role", "log");
    this.input = doc.createElement("input");
    this.input.className = "hilo-debug-console-input";
    this.input.type = "text";
    this.input.spellcheck = false;
    this.input.autocomplete = "off";
    this.input.placeholder = UI_STRINGS.debugger.consolePlaceholder;
    this.input.setAttribute("aria-label", UI_STRINGS.debugger.consolePlaceholder);
    this.input.addEventListener("keydown", (event) => this.onKey(event));
    this.element.append(this.output, this.input);
  }

  /** Adds output (several lines at once is fine; a trailing newline is dropped). */
  append(chunk: string, kind: ConsoleLineKind): void {
    const doc = this.output.ownerDocument;
    const atBottom =
      this.output.scrollHeight - this.output.scrollTop - this.output.clientHeight < 4;
    for (const text of chunk.replace(/\n$/, "").split("\n")) {
      if (this.lines > 0) this.output.append(doc.createTextNode("\n"));
      const line = doc.createElement("span");
      line.className = "hilo-debug-line";
      line.dataset.kind = kind;
      line.textContent = text;
      this.output.append(line);
      this.lines += 1;
    }
    while (this.lines > MAX_OUTPUT_LINES) {
      // A line and the newline after it.
      this.output.firstChild?.remove();
      this.output.firstChild?.remove();
      this.lines -= 1;
    }
    if (atBottom) this.output.scrollTop = this.output.scrollHeight;
  }

  clear(): void {
    this.output.replaceChildren();
    this.lines = 0;
  }

  private onKey(event: KeyboardEvent): void {
    // The editor's and the shell's shortcuts must not see what is typed here.
    event.stopPropagation();
    if (event.key === "Enter") {
      event.preventDefault();
      const expression = this.input.value.trim();
      if (!expression) return;
      this.input.value = "";
      this.history = [...this.history.filter((entry) => entry !== expression), expression].slice(
        -MAX_HISTORY,
      );
      this.historyIndex = this.history.length;
      void this.run(expression);
    } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      if (this.history.length === 0) return;
      event.preventDefault();
      const step = event.key === "ArrowUp" ? -1 : 1;
      this.historyIndex = Math.min(Math.max(this.historyIndex + step, 0), this.history.length);
      this.input.value = this.history[this.historyIndex] ?? "";
    }
  }

  private async run(expression: string): Promise<void> {
    this.append(expression, "input");
    try {
      this.append(await this.evaluate(expression), "result");
    } catch (error: unknown) {
      this.append(error instanceof Error ? error.message : String(error), "error");
    }
  }
}
