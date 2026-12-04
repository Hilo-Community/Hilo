import { UI_STRINGS, uiText } from "../ui/ui-strings.js";
import { formatDuration } from "./duration.js";
import type { TimelineRef, ToolCard } from "./store.js";
import { CardView } from "./tool-card-view.js";

const CHANGE_KINDS = new Set(["edit", "delete", "move"]);

/** What a step of work did, for the summary of its group ("Read 3 files, ran 1 command"). */
export type WorkAction = "read" | "search" | "edit" | "fetch" | "run" | "other";

/** Shell commands that only show a file's content. */
const READ_COMMANDS = new Set([
  "cat",
  "head",
  "tail",
  "sed",
  "less",
  "more",
  "nl",
  "wc",
  "bat",
  "stat",
  "file",
  "du",
  "env",
  "printenv",
]);
/** Shell commands that look for files or text. */
const SEARCH_COMMANDS = new Set([
  "grep",
  "egrep",
  "rg",
  "ag",
  "ack",
  "find",
  "fd",
  "ls",
  "tree",
  "which",
  "whereis",
]);
/** Commands that only set the scene for the next one (`cd src; …`). */
const NEUTRAL_COMMANDS = new Set(["cd", "echo", "printf", "pwd", "export", "set", "true", "sleep"]);
const GIT_READS = new Set(["log", "show", "diff", "status", "blame"]);
const GIT_SEARCHES = new Set(["grep", "ls-files"]);

/**
 * What one shell line does. Agents read and search with the shell too (Claude does it all with
 * `Bash`): `sed -n 1,80p a.ts` is a read, `grep -rn x src | head` a search. A line of several
 * commands is a read or a search only if every command in it is; anything else makes it a run.
 * In a pipeline only the first command counts (`grep … | head` searches).
 */
export function commandAction(command: string): "read" | "search" | "run" {
  let read = false;
  let search = false;
  for (const statement of command.split(/&&|\|\||;|\n/)) {
    const first = statement.split("|")[0]?.trim() ?? "";
    // Assignments before the program (`A=src sed …`, or `A=src` on its own) set the scene.
    const words = first.split(/\s+/).filter(Boolean);
    while (words.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(words[0] ?? "")) words.shift();
    // A path to the program (`/usr/bin/grep`) names the same program.
    const name = (words[0] ?? "").split("/").at(-1) ?? "";
    if (!name || NEUTRAL_COMMANDS.has(name)) continue;
    if (READ_COMMANDS.has(name)) read = true;
    else if (SEARCH_COMMANDS.has(name)) search = true;
    else if (name === "git" && GIT_READS.has(words[1] ?? "")) read = true;
    else if (name === "git" && GIT_SEARCHES.has(words[1] ?? "")) search = true;
    else return "run";
  }
  return search ? "search" : read ? "read" : "run";
}

export function workAction(tool: ToolCard): WorkAction {
  if (tool.kind === "read") return "read";
  if (tool.kind === "search") return "search";
  if (tool.kind === "fetch") return "fetch";
  if (CHANGE_KINDS.has(tool.kind)) return "edit";
  if (tool.kind === "execute") return tool.command ? commandAction(tool.command) : "run";
  return "other";
}

/** "Read 3 files, searched 2 times, ran 1 command": what a group of work did, by kind. */
export function workSummary(tools: readonly ToolCard[]): string {
  const counts = new Map<WorkAction, number>();
  for (const tool of tools) {
    const action = workAction(tool);
    counts.set(action, (counts.get(action) ?? 0) + 1);
  }
  return uiText.workSummary(
    (["read", "search", "edit", "fetch", "run", "other"] as const).flatMap((action) => {
      const count = counts.get(action);
      return count ? [[action, count] as const] : [];
    }),
  );
}

/** One step of the agent's work between two of its messages: a tool call or a thought. */
export type WorkItem = { type: "tool"; tool: ToolCard } | { type: "thought"; id: string };

export type ActivityEntry =
  | TimelineRef
  | { type: "work"; id: string; items: WorkItem[]; tools: ToolCard[] };

/**
 * What the agent did between two messages becomes one "work" group, in order: every tool call
 * (reads, searches, commands) and every thought. Text closes the group; the next tool opens a new
 * one. A change to a file (an edit, a deletion, a move, a proposal) stays outside, as its own card,
 * and splits the group around it.
 *
 * The Appearance setting changes that: "all" (compact) puts file changes in the group too, so a
 * stretch of work is one summary line; "none" (normal and detailed) lists every step on its own.
 */
export function activityEntries(
  timeline: TimelineRef[],
  tools: Map<string, ToolCard>,
  grouping: "work" | "all" | "none" = "work",
): ActivityEntry[] {
  const entries: ActivityEntry[] = [];
  const add = (item: WorkItem, id: string) => {
    const last = entries.at(-1);
    if (last?.type === "work") {
      last.items.push(item);
      if (item.type === "tool") last.tools.push(item.tool);
    } else
      entries.push({
        type: "work",
        id,
        items: [item],
        tools: item.type === "tool" ? [item.tool] : [],
      });
  };
  for (const ref of timeline) {
    if (ref.type === "thought")
      if (grouping === "none") entries.push(ref);
      else add({ type: "thought", id: ref.id }, ref.id);
    else if (ref.type === "tool") {
      const tool = tools.get(ref.id);
      if (!tool) continue;
      // Keep the internal review in session state, outside the visible conversation.
      if (tool.title.trim().toLowerCase() === "guardian review") continue;
      // Edit proposals have their own review cards. The MCP attempts are internal.
      if (!tool.edit && (tool.kind === "propose_edit" || tool.title === "mcp.hilo.propose_edit"))
        continue;
      // Hilo's MCP relay echoes each call the agent already reports under its own name
      // ("mcp.hilo.search_codebase"): only a refused one adds something, the reason.
      if (tool.kind === "query_local_mcp" && tool.status !== "denied" && tool.status !== "failed")
        continue;
      // Changes to files stay in view, as their own cards: they are what the user reviews.
      const change = tool.edit || CHANGE_KINDS.has(tool.kind);
      if (grouping === "none" || (change && grouping !== "all")) entries.push(ref);
      else add({ type: "tool", tool }, ref.id);
    } else entries.push(ref);
  }
  return entries;
}

/**
 * How long a group of work took: from its first start to its last end. Steps saved without their
 * start (older conversations) add their own duration instead. Undefined when nothing is timed.
 */
export function workDuration(
  tools: readonly ToolCard[],
  thoughts: readonly { startedAt: number; durationMs?: number | undefined }[],
): number | undefined {
  let start = Number.POSITIVE_INFINITY;
  let end = Number.NEGATIVE_INFINITY;
  let untimed = 0;
  let known = false;
  for (const { startedAt, durationMs } of [...tools, ...thoughts]) {
    if (startedAt) {
      known = true;
      start = Math.min(start, startedAt);
      end = Math.max(end, startedAt + (durationMs ?? 0));
    } else if (durationMs !== undefined) {
      known = true;
      untimed += durationMs;
    }
  }
  if (!known) return undefined;
  return (Number.isFinite(start) ? end - start : 0) + untimed;
}

/** "1s", "10s", "1m 05s": whole seconds, as a header reads. */
function wholeDuration(ms: number): string {
  return ms < 60_000 ? `${Math.max(1, Math.round(ms / 1000))}s` : formatDuration(ms);
}

/** Reuse existing nodes so streaming does not reset disclosure focus or scroll. */
export function reconcileElements(root: HTMLElement, children: HTMLElement[]): void {
  const wanted = new Set(children);
  for (const child of Array.from(root.children)) {
    if (!wanted.has(child as HTMLElement)) child.remove();
  }
  let next = root.firstChild;
  for (const child of children) {
    if (child === next) next = next.nextSibling;
    else root.insertBefore(child, next);
  }
  while (next) {
    const following = next.nextSibling;
    root.removeChild(next);
    next = following;
  }
}

/**
 * A group of work: "Working…" and open while it is the turn's latest step, then "Completed 6 steps",
 * folded, once text follows or the turn ends. Each tool keeps its own row ("Ran …") that unfolds
 * into its card; thoughts keep their row ("Thought for 3s"). A click on the header always wins.
 */
export class WorkGroupView {
  readonly card: CardView;
  constructor(doc: Document) {
    this.card = new CardView(doc);
    // `hilo-agent-exploration` keeps the compact rows and the guide line on the left.
    this.card.element.classList.add(
      "hilo-agent-activity",
      "hilo-agent-exploration",
      "hilo-agent-work",
    );
    this.card.body.setAttribute("role", "list");
  }
  update(
    tools: ToolCard[],
    children: HTMLElement[],
    active: boolean,
    durationMs: number | undefined,
  ): HTMLElement {
    const waiting = tools.some((tool) => tool.status === "pending");
    const running = tools.some((tool) => tool.status === "running");
    const status = waiting
      ? "pending"
      : active || running
        ? "running"
        : tools.some((tool) => tool.status === "failed")
          ? "failed"
          : tools.some((tool) => tool.status === "denied")
            ? "denied"
            : "done";
    // A finished group says how much it did; how long it took is in its tooltip.
    // A finished group says what it did, by kind; without tools, how many steps it took.
    const label = active
      ? UI_STRINGS.agent.working
      : tools.length
        ? workSummary(tools)
        : uiText.completedSteps(children.length);
    for (const child of children) child.setAttribute("role", "listitem");
    reconcileElements(this.card.body, children);
    this.card.element.dataset.active = String(active);
    // Compact stays one line even while it works; only a question to the reader opens it.
    const compact =
      this.card.element.ownerDocument.documentElement.dataset.toolDensity === "compact";
    const autoOpen = compact ? waiting : active || waiting || running;
    this.card.update("other", status, label, "", children.length > 0, autoOpen);
    if (!active && durationMs !== undefined)
      this.card.header.title = uiText.workedFor(wholeDuration(durationMs));
    return this.card.element;
  }
}
