import { fileTreeIconColor, fileTreeIconSvg } from "../../theme/file-tree-icons.js";
import { TOOL_CHEVRON_ICON, TOOL_KIND_ICONS } from "../../theme/icons.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import { highlightedDiffSource } from "../diff/diff-highlighting.js";
import { type DiffLine, diffLines } from "../diff/diff.js";
import type { ToolCard } from "../store.js";
import { wholeDuration } from "../views/duration.js";
import { reconcileElements } from "../views/reconcile-elements.js";
import type { FileDiff } from "./tool-details.js";

import { baseName, toolPresentation } from "./tool-presentation.js";

/** A diff longer than this is shown short, with a button for the rest. */
const PREVIEW_ROWS = 18;
function el<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  className: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Persistent disclosure shell: lifecycle changes never reset the user's choice or focus. */
export class CardView {
  readonly element: HTMLElement;
  readonly header: HTMLButtonElement;
  readonly body: HTMLElement;
  readonly label: HTMLElement;
  readonly target: HTMLElement;
  readonly extra: HTMLElement;
  private readonly icon: HTMLElement;
  private readonly disclosure: HTMLElement;
  private readonly chevron: HTMLElement;
  private readonly state: HTMLElement;
  private userOpen: boolean | undefined;
  private headerAction: (() => void) | undefined;
  constructor(doc: Document) {
    this.element = el(doc, "article", "hilo-agent-card");
    this.header = el(doc, "button", "hilo-agent-card-header");
    this.header.type = "button";
    this.icon = el(doc, "span", "hilo-agent-card-icon");
    this.icon.setAttribute("aria-hidden", "true");
    const copy = el(doc, "span", "hilo-agent-card-copy");
    this.label = el(doc, "span", "hilo-agent-card-verb");
    this.target = el(doc, "span", "hilo-agent-card-target");
    copy.append(this.label, this.target);
    this.extra = el(doc, "span", "hilo-agent-card-extra");
    this.state = el(doc, "span", "hilo-agent-card-state");
    this.chevron = el(doc, "span", "hilo-agent-card-chevron");
    this.chevron.setAttribute("aria-hidden", "true");
    this.chevron.innerHTML = TOOL_CHEVRON_ICON;
    this.header.append(this.icon, copy, this.extra, this.state, this.chevron);
    this.disclosure = el(doc, "div", "hilo-agent-card-disclosure");
    const clip = el(doc, "div", "hilo-agent-card-clip");
    this.body = el(doc, "div", "hilo-agent-card-body");
    clip.append(this.body);
    this.disclosure.append(clip);
    this.element.append(this.header, this.disclosure);
    this.header.addEventListener("click", () => {
      if (this.headerAction) {
        this.headerAction();
        return;
      }
      this.userOpen = this.header.getAttribute("aria-expanded") !== "true";
      this.setOpen(this.userOpen);
    });
  }
  update(
    kind: string,
    status: ToolCard["status"],
    verb: string,
    target: string,
    hasBody: boolean,
    autoOpen = false,
    /** A file card shows the icon of that file's type instead of the kind's. */
    file?: string,
    /**
     * The body changed in this same update: if the card folds by itself now, it folds at once.
     * Animated, the fold would start from the new, never-seen content (a command's whole output
     * arriving with its end), so the conversation would grow by it and shrink back: a jolt.
     */
    bodyChanged = false,
    headerAction?: () => void,
  ): void {
    this.element.dataset.status = status;
    this.icon.className = `hilo-agent-card-icon${file ? ` explorer-icon ${fileTreeIconColor(file)}` : ""}`;
    this.icon.innerHTML = file
      ? fileTreeIconSvg(file)
      : ((Object.hasOwn(TOOL_KIND_ICONS, kind) ? TOOL_KIND_ICONS[kind] : TOOL_KIND_ICONS.other) ??
        "");
    this.label.textContent = verb;
    this.target.textContent = target;
    const stateLabel = UI_STRINGS.agent.toolStates[status];
    const detail = this.extra.getAttribute("aria-label");
    this.header.setAttribute(
      "aria-label",
      `${verb}${target ? ` ${target}` : ""} · ${stateLabel}${detail ? ` · ${detail}` : ""}`,
    );
    this.header.title = `${verb} ${target}`.trim();
    this.state.textContent = status === "denied" ? "■" : status === "pending" ? "!" : "";
    if (this.state.textContent) this.header.insertBefore(this.state, this.chevron);
    else this.state.remove();
    this.state.setAttribute("aria-hidden", "true");
    this.headerAction = headerAction;
    this.header.disabled = !hasBody && !headerAction;
    this.chevron.hidden = !hasBody;
    const open = hasBody && (this.userOpen ?? autoOpen);
    const folding = !open && this.element.dataset.open === "true" && this.userOpen === undefined;
    this.setOpen(open, folding && bodyChanged);
    if (headerAction) this.header.removeAttribute("aria-expanded");
  }
  private setOpen(open: boolean, instant = false): void {
    if (instant) {
      this.element.dataset.instant = "";
      const win = this.element.ownerDocument.defaultView;
      const clear = () => delete this.element.dataset.instant;
      if (win?.requestAnimationFrame)
        win.requestAnimationFrame(() => win.requestAnimationFrame(clear));
      else clear();
    }
    this.element.dataset.open = String(open);
    this.header.setAttribute("aria-expanded", String(open));
    // Inert removes closed descendants from keyboard navigation while CSS animates the grid.
    this.disclosure.inert = !open;
    this.disclosure.setAttribute("aria-hidden", String(!open));
  }
}

export class ToolCardView {
  readonly card: CardView;
  private previous: ToolCard | undefined;
  private density: string | undefined;
  private failed = false;
  private commandBlock: HTMLElement | undefined;
  private commandOutput: { frame: HTMLElement; text: HTMLElement } | undefined;
  /** Files whose long diff the reader opened in full; kept when the card updates. */
  private readonly expanded = new Set<string>();
  constructor(private readonly doc: Document) {
    this.card = new CardView(doc);
    this.card.element.classList.add("hilo-agent-tool", "hilo-agent-activity");
  }
  update(tool: ToolCard, openLocation: (path: string, line: number) => void): HTMLElement {
    // The Appearance setting: compact and normal show one line per step, detailed opens every one.
    const density = this.doc.documentElement.dataset.toolDensity;
    if (tool === this.previous && density === this.density) return this.card.element;
    this.density = density;
    const {
      kind,
      category,
      status: unifiedStatus,
      variant,
      verb,
      target,
      mcpServer,
      detail,
      command,
      locations,
      diffs,
      arguments: presentedArgs,
    } = toolPresentation(tool);
    const thinking = kind === "think";
    this.card.element.classList.toggle("hilo-agent-thinking", thinking);
    this.card.element.dataset.variant = variant;
    this.card.element.dataset.kind = kind;
    this.card.element.dataset.category = category;
    this.card.element.dataset.unifiedStatus = unifiedStatus;
    if (mcpServer) this.card.element.dataset.mcpServer = mcpServer;
    else delete this.card.element.dataset.mcpServer;
    const changes = diffs.map((file) => {
      const lines = diffLines(file.oldText, file.newText);
      return {
        file,
        lines,
        added: lines.filter((line) => line.kind === "+").length,
        removed: lines.filter((line) => line.kind === "-").length,
      };
    });
    const first = changes[0]?.file;
    this.card.extra.replaceChildren();
    if (first) {
      const added = changes.reduce((sum, change) => sum + change.added, 0);
      const removed = changes.reduce((sum, change) => sum + change.removed, 0);
      this.card.extra.setAttribute("aria-label", uiText.diffCount(added, removed));
      this.card.extra.append(...this.counts(added, removed));
    } else {
      this.card.extra.removeAttribute("aria-label");
      // A tool that took a while says so; the quick ones need no number.
      if (variant !== "diff" && tool.durationMs !== undefined && tool.durationMs >= 1000)
        this.card.extra.append(
          el(this.doc, "span", "hilo-agent-card-time", wholeDuration(tool.durationMs)),
        );
    }
    const body: HTMLElement[] = [];
    const readLocation =
      kind === "read" && locations.length === 1 && !tool.reason && !tool.truncated
        ? locations[0]
        : undefined;
    if (!readLocation) {
      for (const text of detail) body.push(el(this.doc, "p", "hilo-agent-card-note", text));
    }
    if (variant === "command") {
      const block = this.command(tool, command);
      if (block.childElementCount) body.push(block);
    } else if (thinking && tool.output)
      body.push(el(this.doc, "p", "hilo-agent-thought-text", tool.output));
    else if (changes.length) {
      if (tool.edit && !tool.diffs?.length) {
        const note = el(this.doc, "p", "hilo-agent-card-note", UI_STRINGS.agent.proposal);
        note.title = `${UI_STRINGS.agent.baseRevision}: ${tool.edit.baseContentHash}`;
        body.push(note);
      }
      for (const change of changes) {
        if (changes.length > 1)
          body.push(this.fileHead(change.file.path, change.added, change.removed));
        body.push(...this.preview(change.file, change.lines));
      }
    }
    if (tool.reason) body.push(el(this.doc, "p", "hilo-agent-card-note", tool.reason));
    if (presentedArgs.length && variant === "simple" && !["read", "move", "think"].includes(kind)) {
      const args = el(this.doc, "dl", "hilo-agent-arguments");
      for (const [key, value] of presentedArgs)
        args.append(el(this.doc, "dt", "", key), el(this.doc, "dd", "", value));
      body.push(args);
    }
    if (variant !== "command" && !thinking && !readLocation && tool.output)
      body.push(el(this.doc, "pre", "hilo-agent-list", tool.output));
    if (locations.length && !readLocation) {
      const list = el(this.doc, "div", "hilo-agent-locations");
      for (const location of locations) {
        const link = el(
          this.doc,
          "button",
          "hilo-agent-location",
          variant === "diff" ? baseName(location.path) : `${location.path}:${location.line}`,
        );
        link.type = "button";
        link.title = `${location.path}:${location.line}`;
        link.addEventListener("click", () => openLocation(location.path, location.line));
        list.append(link);
      }
      body.push(list);
    }
    if (tool.truncated)
      body.push(el(this.doc, "p", "hilo-agent-card-note", UI_STRINGS.agent.truncated));
    reconcileElements(this.card.body, body);
    // A command opens on its first failure; subsequent updates preserve a manual toggle.
    this.failed ||= tool.status === "failed";
    const iconPath =
      variant === "diff" && changes.length <= 1 ? (first?.path ?? locations[0]?.path) : undefined;
    const autoOpen =
      // A command shows its output while it runs, and folds again when it is done.
      (variant === "command" && (this.failed || tool.status === "running")) ||
      (thinking ? tool.status === "running" : !!tool.reason);
    this.card.update(
      kind,
      tool.status,
      verb,
      target,
      body.length > 0,
      density === "detailed" ? true : density ? !!tool.reason : autoOpen,
      iconPath ? baseName(iconPath) : undefined,
      tool.output !== this.previous?.output,
      readLocation ? () => openLocation(readLocation.path, readLocation.line) : undefined,
    );
    if (readLocation)
      this.card.header.title = [`${readLocation.path}:${readLocation.line}`, ...detail].join("\n");
    else if (iconPath) this.card.header.title = iconPath;
    this.previous = tool;
    return this.card.element;
  }
  private counts(added: number, removed: number): HTMLElement[] {
    return [
      el(this.doc, "span", "hilo-agent-diff-added", `+${added}`),
      el(this.doc, "span", "hilo-agent-diff-removed", `−${removed}`),
    ];
  }
  /** The row naming one of several files in a card, with its own counts. */
  private fileHead(path: string, added: number, removed: number): HTMLElement {
    const head = el(this.doc, "div", "hilo-agent-file-head");
    const icon = el(
      this.doc,
      "span",
      `hilo-agent-card-icon explorer-icon ${fileTreeIconColor(baseName(path))}`,
    );
    icon.innerHTML = fileTreeIconSvg(baseName(path));
    icon.setAttribute("aria-hidden", "true");
    const name = el(this.doc, "span", "hilo-agent-file-name", baseName(path));
    name.title = path;
    head.append(icon, name, el(this.doc, "span", "hilo-agent-card-extra"));
    head.lastElementChild?.append(...this.counts(added, removed));
    return head;
  }
  /** The diff of one file: short at first when it is long, with a button for the rest. */
  private preview(file: FileDiff, lines: DiffLine[]): HTMLElement[] {
    const pre = diffView(this.doc, lines, file.path, file);
    const out: HTMLElement[] = [pre];
    if (lines.length > PREVIEW_ROWS) {
      const more = el(this.doc, "button", "hilo-agent-diff-more");
      more.type = "button";
      more.innerHTML = TOOL_CHEVRON_ICON;
      const show = (expanded: boolean) => {
        pre.dataset.expanded = String(expanded);
        more.dataset.expanded = String(expanded);
        const label = expanded ? UI_STRINGS.agent.showLess : UI_STRINGS.agent.showAll;
        more.setAttribute("aria-label", label);
        more.title = label;
        more.setAttribute("aria-expanded", String(expanded));
        if (expanded) this.expanded.add(file.path);
        else this.expanded.delete(file.path);
      };
      show(this.expanded.has(file.path));
      more.addEventListener("click", () => show(pre.dataset.expanded !== "true"));
      out.push(more);
    }
    if (file.truncated)
      out.push(el(this.doc, "p", "hilo-agent-card-note", UI_STRINGS.agent.truncated));
    return out;
  }
  private command(tool: ToolCard, command: string): HTMLElement {
    this.commandBlock ??= el(this.doc, "div", "hilo-agent-command");
    const block = this.commandBlock;
    const children: HTMLElement[] = [];
    if (command) {
      const source = el(this.doc, "pre", "hilo-agent-command-source");
      source.setAttribute("aria-label", UI_STRINGS.agent.command);
      source.append(
        el(this.doc, "span", "hilo-agent-command-prompt", "$ "),
        this.doc.createTextNode(command),
      );
      children.push(source);
    }
    if (tool.output) {
      if (!this.commandOutput) {
        const frame = el(this.doc, "div", "hilo-agent-output-fades");
        const text = el(this.doc, "pre", "hilo-agent-command-output");
        text.tabIndex = 0;
        text.setAttribute("aria-label", UI_STRINGS.agent.output);
        frame.append(text);
        this.commandOutput = { frame, text };
      }
      const { frame, text } = this.commandOutput;
      if (text.textContent !== tool.output) text.textContent = tool.output;
      children.push(frame);
    }
    // A result line only when something went wrong: a command that worked needs no "Done".
    const result =
      tool.status === "denied"
        ? UI_STRINGS.agent.stopped
        : tool.exitCode !== undefined && tool.exitCode !== 0
          ? uiText.exitCode(tool.exitCode)
          : tool.status === "failed"
            ? UI_STRINGS.agent.toolStates.failed
            : "";
    if (result) children.push(el(this.doc, "p", "hilo-agent-command-result", result));
    reconcileElements(block, children);
    return block;
  }
}

/** A read-only diff; skipped context advances both UTF-independent line counters. */
export function diffView(
  doc: Document,
  lines: DiffLine[],
  path: string,
  source?: Pick<FileDiff, "oldText" | "newText">,
  showBothNumbers = false,
): HTMLElement {
  const pre = el(doc, "pre", "hilo-agent-diff");
  pre.tabIndex = 0;
  pre.setAttribute("aria-label", uiText.proposedDiff(path));
  let oldLine = 1;
  let newLine = 1;
  // Parse both revisions separately: deleted text cannot change the new revision's grammar.
  const before = source ? highlightedDiffSource(source.oldText, path) : [];
  const after = source ? highlightedDiffSource(source.newText, path) : [];
  if (!lines.length) pre.textContent = UI_STRINGS.agent.noChange;
  const appendLine = (
    row: HTMLElement,
    kind: " " | "+" | "-",
    text: string,
    old: number,
    next: number,
  ) => {
    const number = (value: string) => {
      const node = el(doc, "span", "hilo-agent-line-number", value);
      node.setAttribute("aria-hidden", "true");
      return node;
    };
    if (showBothNumbers) {
      row.append(number(kind === "+" ? "" : String(old)), number(kind === "-" ? "" : String(next)));
    } else {
      row.append(
        number(String(kind === "-" ? old : next)),
        el(doc, "span", "hilo-agent-diff-prefix", kind),
      );
    }
    const code = el(doc, "span", "hilo-agent-diff-text");
    const parts = kind === "-" ? before[old - 1] : after[next - 1];
    if (parts?.length) {
      for (const part of parts) code.append(el(doc, "span", part.classes, part.text));
    } else code.textContent = text;
    row.append(code, doc.createTextNode("\n"));
  };
  const context = showBothNumbers ? source?.newText.split("\n") : undefined;
  for (const line of lines) {
    const row = el(doc, "span", "hilo-agent-diff-line");
    row.dataset.kind = line.kind;
    if (line.kind === "…") {
      const label = uiText.unchangedLines(line.skipped);
      if (context) {
        const firstOld = oldLine;
        const firstNew = newLine;
        const toggle = el(doc, "button", "hilo-agent-diff-gap", label);
        toggle.type = "button";
        toggle.setAttribute("aria-expanded", "false");
        const expanded: HTMLElement[] = [];
        toggle.addEventListener("click", () => {
          if (expanded.length === line.skipped) {
            for (const item of expanded.splice(0)) item.remove();
            toggle.setAttribute("aria-expanded", "false");
            toggle.textContent = label;
            return;
          }
          const start = expanded.length;
          const insertAfter = expanded.at(-1) ?? row;
          const fragment = doc.createDocumentFragment();
          for (let i = start; i < Math.min(start + 100, line.skipped); i += 1) {
            const item = el(doc, "span", "hilo-agent-diff-line");
            item.dataset.kind = " ";
            appendLine(item, " ", context[firstNew + i - 1] ?? "", firstOld + i, firstNew + i);
            expanded.push(item);
            fragment.append(item);
          }
          insertAfter.after(fragment);
          const remaining = line.skipped - expanded.length;
          toggle.textContent = remaining
            ? uiText.unchangedLines(remaining)
            : UI_STRINGS.agent.showLess;
          toggle.setAttribute("aria-expanded", "true");
        });
        row.append(toggle);
      } else row.append(el(doc, "span", "hilo-agent-diff-gap", label));
      oldLine += line.skipped;
      newLine += line.skipped;
      row.append(doc.createTextNode("\n"));
    } else {
      appendLine(row, line.kind, line.text, oldLine, newLine);
      if (line.kind !== "+") oldLine++;
      if (line.kind !== "-") newLine++;
    }
    pre.append(row);
  }
  return pre;
}
