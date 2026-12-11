import { UI_STRINGS, uiText } from "../ui/ui-strings.js";
import type { ToolCard } from "./store.js";
import { type FileDiff, fileDiscoveryPattern, isWorktreePath } from "./tool-details.js";

export type ToolKind = keyof typeof UI_STRINGS.agent.toolVerbs;
export type ToolVariant = "simple" | "command" | "diff";

export function toolVariant(kind: string): ToolVariant {
  if (kind === "execute") return "command";
  if (kind === "edit" || kind === "delete") return "diff";
  return "simple";
}

export const baseName = (path: string) => path.slice(path.lastIndexOf("/") + 1);

/** ACP echoes the Hilo MCP call under different names depending on the agent. */
export function isProposalEcho(tool: ToolCard): boolean {
  return !tool.edit && /^(?:mcp\.hilo\.|hilo-)propose_edit$/i.test(tool.title.trim());
}

function argument(tool: ToolCard, ...keys: string[]): string | undefined {
  for (const key of keys) {
    const value = tool.arguments?.find(([name]) => name === key)?.[1];
    if (value?.trim()) return value;
  }
  return undefined;
}

export function displayToolKind(tool: ToolCard): ToolKind {
  if (tool.edit) return "edit";
  const kind = Object.hasOwn(UI_STRINGS.agent.toolVerbs, tool.kind)
    ? (tool.kind as ToolKind)
    : "other";
  if (kind === "other" && tool.diffs?.length) return "edit";
  if (kind === "other" && tool.command) return "execute";
  // A file discovery call can be advertised as a read, without any readable file yet.
  if (
    (kind === "read" || kind === "other") &&
    (tool.discoveryPattern || fileDiscoveryPattern(tool.title))
  )
    return "search";
  if (kind !== "other") return kind;
  if (argument(tool, "glob") || /^search(?:ing|ed)?\b/i.test(tool.title)) return "search";
  if (/^(?:read|reading)(?:\s|$)/i.test(tool.title) && tool.locations.length) return "read";
  return "other";
}

export function toolDiffs(tool: ToolCard): FileDiff[] {
  if (tool.diffs?.length) return tool.diffs;
  const edit = tool.edit;
  return edit ? [{ path: edit.path, oldText: edit.oldText, newText: edit.newText }] : [];
}

export function toolPresentation(tool: ToolCard) {
  const kind = displayToolKind(tool);
  const variant = toolVariant(kind);
  const title = tool.title.trim();
  const genericTitle =
    !title ||
    title.toLowerCase() === "terminal" ||
    title.toLowerCase() === UI_STRINGS.agent.toolCall.toLowerCase();
  const path = argument(tool, "filePath", "file_path", "path");
  const locations =
    kind === "read" && !tool.locations.length && !tool.truncated && path && isWorktreePath(path)
      ? [{ path, line: 1 }]
      : tool.locations;
  const diffs = variant === "diff" ? toolDiffs(tool) : [];
  const command = variant === "command" ? tool.command?.trim() || (genericTitle ? "" : title) : "";
  const pattern =
    kind === "search"
      ? (argument(tool, "pattern", "glob", "query", "regex", "searchTerm")?.trim() ??
        tool.discoveryPattern ??
        fileDiscoveryPattern(title))
      : undefined;
  const tense = tool.status === "running" ? 1 : tool.status === "done" ? 2 : 0;
  let verb: string = UI_STRINGS.agent.toolVerbs[kind][tense];
  let target = genericTitle ? "" : title;
  if (kind === "execute") {
    target = command;
    if (tool.background && tool.status === "done") verb = UI_STRINGS.agent.inBackground;
    else if (!command && (tool.status === "pending" || tool.status === "running"))
      verb = UI_STRINGS.agent.preparingCommand;
  } else if (kind === "search") target = pattern ?? target;
  else if (variant === "diff") {
    const file = diffs[0]?.path ?? locations[0]?.path ?? path;
    if (diffs.length > 1) {
      verb = `${verb} ${uiText.fileCount(diffs.length)}`;
      target = "";
    } else if (file) target = baseName(file);
  } else target = locations[0]?.path ?? target;

  if (tool.edit) verb = UI_STRINGS.agent.proposedEdit;
  else if (tool.kind === "propose_edit") {
    verb = UI_STRINGS.agent.proposalFailed;
    target = locations[0] ? baseName(locations[0].path) : "";
  }

  const repeat = new Set([verb, target].map((text) => text.toLowerCase()));
  for (const label of UI_STRINGS.agent.toolVerbs[kind]) {
    repeat.add(label.toLowerCase());
    repeat.add(`${label} ${target}`.toLowerCase());
    if (locations[0]) repeat.add(`${label} ${locations[0].path}`.toLowerCase());
  }
  const detail = [...new Set([tool.description, genericTitle ? undefined : title])].filter(
    (line): line is string =>
      !!line &&
      !repeat.has(line.toLowerCase()) &&
      !(pattern && fileDiscoveryPattern(line) === pattern),
  );
  return { kind, variant, verb, target, detail, command, locations, diffs };
}
