import { UI_STRINGS } from "../../ui/ui-strings.js";
import type { DebugCommandMessage } from "./debug-panel.js";
import { field, int, list, text } from "./debug-values.js";

type Request = (command: DebugCommandMessage) => Promise<unknown>;

const CHEVRON =
  '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="12" height="12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m9 6 6 6-6 6"/></svg>';
/** A node nested deeper than this is not expanded (cyclic objects). */
const MAX_DEPTH = 12;
const INDENT_PX = 12;

interface Node {
  /** Shown before the value: a variable name, or a scope name (no value). */
  readonly name: string;
  readonly value: string | null;
  readonly type: string;
  /** > 0 when the node has children. */
  readonly reference: number;
  /** Reference of the scope/object holding this variable (for `setVariable`). */
  readonly parent: number | null;
  /** Remembered across stops so the same objects stay open. */
  readonly key: string;
}

/**
 * The paused frame's variables, as a tree: one node per scope, objects open lazily, a value
 * can be edited with a double click. What is open is kept from one stop to the next.
 */
export class VariableTree {
  readonly element: HTMLElement;
  private readonly expanded = new Set<string>();
  /** Bumped when another frame is shown: answers for the previous one are dropped. */
  private version = 0;

  constructor(
    private readonly doc: Document,
    private readonly request: Request,
  ) {
    this.element = doc.createElement("div");
    this.element.className = "hilo-debug-variables";
    this.element.dataset.empty = UI_STRINGS.debugger.noVariables;
    this.element.setAttribute("role", "tree");
  }

  /** Shows the scopes of a frame; the first cheap scope is open the first time. */
  async show(frameId: number): Promise<void> {
    const version = ++this.version;
    const scopes = await this.request({ Scopes: { frame_id: frameId } });
    if (version !== this.version) return;
    const nodes = list(field(scopes, "scopes")).map((scope, index) => {
      const name = text(field(scope, "name"), `Scope ${index + 1}`);
      const node: Node = {
        name,
        value: null,
        type: "scope",
        reference: int(field(scope, "variablesReference")) ?? 0,
        parent: null,
        key: name,
      };
      return { node, expensive: field(scope, "expensive") === true };
    });
    if (!nodes.some(({ node }) => this.expanded.has(node.key))) {
      const first = nodes.find(({ expensive }) => !expensive);
      if (first) this.expanded.add(first.node.key);
    }
    const elements = nodes.map(({ node }) => this.nodeElement(node, 0, version));
    this.element.replaceChildren(...elements);
  }

  clear(): void {
    this.version += 1;
    this.element.replaceChildren();
  }

  collapseAll(): void {
    this.expanded.clear();
    for (const node of this.element.querySelectorAll<HTMLElement>("[aria-expanded='true']")) {
      this.setOpen(node, false);
    }
  }

  private nodeElement(node: Node, depth: number, version: number): HTMLElement {
    const doc = this.doc;
    const item = doc.createElement("div");
    item.className = "hilo-debug-node";
    item.setAttribute("role", "treeitem");
    item.dataset.kind = node.type === "scope" ? "scope" : "variable";
    const row = doc.createElement("div");
    row.className = "hilo-debug-row hilo-debug-tree-row";
    row.style.paddingLeft = `${depth * INDENT_PX}px`;
    const twisty = doc.createElement("span");
    twisty.className = "hilo-debug-twisty";
    const name = doc.createElement("span");
    name.className = "hilo-debug-row-name";
    name.textContent = node.name;
    row.append(twisty, name);
    if (node.value !== null) {
      const separator = doc.createElement("span");
      separator.className = "hilo-debug-row-separator";
      separator.textContent = ": ";
      const value = doc.createElement("span");
      value.className = "hilo-debug-row-detail hilo-debug-value";
      value.dataset.type = node.type;
      value.textContent = node.value;
      row.append(separator, value);
      row.title = `${node.name}: ${node.value}`;
      if (node.parent !== null) {
        const parent = node.parent;
        value.addEventListener("dblclick", (event) => {
          event.stopPropagation();
          this.editValue(value, parent, node.name);
        });
      }
    }
    item.append(row);
    if (node.reference > 0 && depth < MAX_DEPTH) {
      twisty.innerHTML = CHEVRON;
      const children = doc.createElement("div");
      children.setAttribute("role", "group");
      item.append(children);
      item.setAttribute("aria-expanded", "false");
      let loaded = false;
      const load = async () => {
        if (loaded) return;
        loaded = true;
        try {
          const answer = await this.request({ Variables: { variables_reference: node.reference } });
          if (version !== this.version) return;
          children.replaceChildren(
            ...list(field(answer, "variables")).map((variable) =>
              this.nodeElement(
                {
                  name: text(field(variable, "name"), "?"),
                  value: text(field(variable, "value")),
                  type: text(field(variable, "type")),
                  reference: int(field(variable, "variablesReference")) ?? 0,
                  parent: node.reference,
                  key: `${node.key}\u0000${text(field(variable, "name"))}`,
                },
                depth + 1,
                version,
              ),
            ),
          );
        } catch {
          loaded = false; // the program moved on; try again next time
        }
      };
      row.addEventListener("click", () => {
        const open = item.getAttribute("aria-expanded") !== "true";
        if (open) this.expanded.add(node.key);
        else this.expanded.delete(node.key);
        this.setOpen(item, open);
        if (open) void load();
      });
      if (this.expanded.has(node.key)) {
        this.setOpen(item, true);
        void load();
      }
    }
    return item;
  }

  private setOpen(item: HTMLElement, open: boolean): void {
    item.setAttribute("aria-expanded", String(open));
    const group = item.querySelector<HTMLElement>(":scope > [role='group']");
    if (group) group.hidden = !open;
  }

  /** Replaces the value with an input; Enter sets it in the program. */
  private editValue(value: HTMLElement, parent: number, name: string): void {
    const input = this.doc.createElement("input");
    input.className = "hilo-debug-inline-input";
    input.type = "text";
    input.spellcheck = false;
    input.value = value.textContent ?? "";
    input.setAttribute("aria-label", `${UI_STRINGS.debugger.setValue}: ${name}`);
    value.hidden = true;
    value.after(input);
    input.focus();
    input.select();
    let done = false;
    const finish = async (commit: boolean) => {
      if (done) return;
      done = true;
      const next = input.value;
      input.remove();
      value.hidden = false;
      if (!commit || next === value.textContent) return;
      try {
        const answer = await this.request({
          SetVariable: { variables_reference: parent, name, value: next },
        });
        value.textContent = text(field(answer, "value"), next);
        value.classList.remove("hilo-debug-value-error");
      } catch (error: unknown) {
        value.title = error instanceof Error ? error.message : String(error);
        value.classList.add("hilo-debug-value-error");
      }
    };
    input.addEventListener("keydown", (event) => {
      event.stopPropagation();
      if (event.key === "Enter") void finish(true);
      else if (event.key === "Escape") void finish(false);
    });
    input.addEventListener("blur", () => void finish(true));
  }
}
