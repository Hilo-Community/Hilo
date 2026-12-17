import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import type { TimelineRef, ToolCard } from "../store.js";
import { CardView } from "../tools/tool-card-view.js";
import { displayToolKind, isProposalEcho } from "../tools/tool-presentation.js";
import { wholeDuration } from "./duration.js";
import { reconcileElements } from "./reconcile-elements.js";

const CHANGE_KINDS = new Set(["edit", "delete", "move"]);

/** What a step of work did, for the summary of its group ("Read 3 files, ran 1 command"). */
export type WorkAction =
  | "read"
  | "search"
  | "edit"
  | "propose"
  | "proposalFailed"
  | "fetch"
  | "run"
  | "other";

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
  if (tool.edit) return "propose";
  if (tool.kind === "propose_edit") return "proposalFailed";
  const kind = displayToolKind(tool);
  if (kind === "search" || kind === "read" || kind === "fetch") return kind;
  if (CHANGE_KINDS.has(kind)) return "edit";
  if (kind === "execute") return tool.command ? commandAction(tool.command) : "run";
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
    (
      ["read", "search", "edit", "propose", "proposalFailed", "fetch", "run", "other"] as const
    ).flatMap((action) => {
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
  const isLocationOnlyEcho = (tool: ToolCard, neighbor: TimelineRef | undefined): boolean => {
    if (
      tool.kind !== "edit" ||
      tool.status !== "done" ||
      tool.edit ||
      tool.diffs?.length ||
      tool.reason ||
      tool.locations.length !== 1 ||
      neighbor?.type !== "tool"
    )
      return false;
    const proposal = tools.get(neighbor.id);
    return proposal?.status === "done" && proposal.edit?.path === tool.locations[0]?.path;
  };
  const seenTools = new Set<string>();
  for (const [index, ref] of timeline.entries()) {
    if (ref.type === "thought")
      if (grouping === "none") entries.push(ref);
      else add({ type: "thought", id: ref.id }, ref.id);
    else if (ref.type === "tool") {
      const tool = tools.get(ref.id);
      if (!tool || seenTools.has(ref.id)) continue;
      seenTools.add(ref.id);
      // ACP can also report the MCP proposal as a separate, location-only edit.
      if (
        isLocationOnlyEcho(tool, timeline[index - 1]) ||
        isLocationOnlyEcho(tool, timeline[index + 1])
      )
        continue;
      // Keep the internal review in session state, outside the visible conversation.
      if (tool.title.trim().toLowerCase() === "guardian review") continue;
      // The relay supplies the proposal or its error, so the ACP echo adds no information.
      if (isProposalEcho(tool)) continue;
      if (
        !tool.edit &&
        tool.kind === "propose_edit" &&
        tool.status !== "failed" &&
        tool.status !== "denied"
      )
        continue;
      // Hilo's MCP relay echoes each call the agent already reports under its own name
      // ("mcp.hilo.search_codebase"): only a refused one adds something, the reason.
      if (tool.kind === "query_local_mcp" && tool.status !== "denied" && tool.status !== "failed")
        continue;
      // Changes to files stay in view, as their own cards: they are what the user reviews.
      const change = tool.edit || CHANGE_KINDS.has(displayToolKind(tool));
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

/**
 * A group of work: "Working…" and open while it is the turn's latest step, then "Completed 6 steps",
 * folded, once text follows or the turn ends. Each tool keeps its own row ("Ran …") that unfolds
 * into its card; thoughts keep their row ("Thought for 3s"). A click on the header always wins.
 */
export class WorkGroupView {
  readonly card: CardView;
  private wasActive = false;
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
    const instantFold = this.wasActive && !active;
    this.wasActive = active;
    this.card.update(
      "other",
      status,
      label,
      "",
      children.length > 0,
      autoOpen,
      undefined,
      instantFold,
    );
    if (!active && durationMs !== undefined)
      this.card.header.title = uiText.workedFor(wholeDuration(durationMs));
    return this.card.element;
  }
}
