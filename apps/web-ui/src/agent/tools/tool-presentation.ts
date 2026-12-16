import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import type { ToolCard } from "../store.js";
import {
  type FileDiff,
  cleanWorktreePath,
  fileDiscoveryPattern,
  isWorktreePath,
} from "./tool-details.js";

export type ToolKind = keyof typeof UI_STRINGS.agent.toolVerbs;
export type ToolVariant = "simple" | "command" | "diff";

/** Standardized cross-agent tool category across Codex, Claude Code, Copilot, Local ACP, and MCP. */
export type UnifiedToolCategory =
  | "read"
  | "edit"
  | "command"
  | "search"
  | "web"
  | "mcp"
  | "think"
  | "other";

/** Standardized lifecycle state across all ACP providers. */
export type UnifiedToolStatus = "pending" | "running" | "completed" | "failed";

export interface UnifiedToolPresentation {
  readonly kind: ToolKind;
  readonly category: UnifiedToolCategory;
  readonly status: UnifiedToolStatus;
  readonly variant: ToolVariant;
  readonly verb: string;
  readonly target: string;
  readonly mcpServer?: string;
  readonly detail: string[];
  readonly command: string;
  readonly locations: { path: string; line: number }[];
  readonly diffs: FileDiff[];
  readonly arguments: [string, string][];
}

export function toolVariant(kind: string): ToolVariant {
  if (kind === "execute") return "command";
  if (kind === "edit" || kind === "delete") return "diff";
  return "simple";
}

export function unifiedToolStatus(status: ToolCard["status"]): UnifiedToolStatus {
  if (status === "done") return "completed";
  if (status === "failed" || status === "denied") return "failed";
  if (status === "running") return "running";
  return "pending";
}

export const baseName = (path: string) =>
  path.slice(Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1);

/** ACP echoes the Hilo MCP call under different names depending on the agent. */
export function isProposalEcho(tool: ToolCard): boolean {
  return (
    !tool.edit && /^(?:mcp\.hilo\.|mcp__hilo__|hilo[-/])propose_edit$/i.test(tool.title.trim())
  );
}

function argument(tool: ToolCard, ...keys: string[]): string | undefined {
  for (const key of keys) {
    const value = tool.arguments?.find(([name]) => name === key)?.[1];
    if (value?.trim()) return value;
  }
  return undefined;
}

function positiveLine(value: string | undefined): number {
  if (!value) return 1;
  const parsed = Number(value.trim());
  return Number.isSafeInteger(parsed) && parsed > 0 ? parsed : 1;
}

const COMMAND_NAMES =
  /^(?:terminal|bash|sh|zsh|shell|exec_command|exec|local_shell|container\.exec|write_stdin|run_command|run_in_terminal|command)$/i;
const EDIT_NAMES =
  /^(?:edit|multi_edit|multiedit|write|notebook_edit|notebookedit|apply_patch|apply\s+patch|patch|edit_file|write_file|create_file|update_file|overwrite_file|replace_string_in_file|insert_edit_into_file|str_replace|str_replace_editor)$/i;
const DELETE_NAMES = /^(?:delete|delete_file|remove_file)$/i;
const MOVE_NAMES = /^(?:move|move_file|rename|rename_file)$/i;
const READ_NAMES = /^(?:read|view|read_file|view_file|open_file|get_file|get_file_contents)$/i;
const SEARCH_NAMES =
  /^(?:search|grep|glob|find|rg|ls|list_dir|list_directory|file_search|code_search|grep_search|find_by_name)$/i;
const WEB_NAMES =
  /^(?:fetch|web|web_search|web_fetch|webfetch|websearch|fetch_webpage|open_url|http_request)$/i;
const THINK_NAMES = /^(?:think|thinking|reasoning)$/i;

const WORKSPACE_DIR_PREFIXES = new Set([
  "src",
  "app",
  "apps",
  "crates",
  "packages",
  "lib",
  "test",
  "tests",
  "docs",
  "scripts",
  "bin",
  "public",
  "assets",
  "config",
]);

/** Extracts `ToolName` and `arg` from `ToolName(arg)` titles emitted by Claude-style agents. */
function splitCallTitle(title: string): { head: string; arg?: string } {
  const match = /^([A-Za-z][A-Za-z0-9_.:-]*)\(([\s\S]+)\)$/.exec(title.trim());
  if (!match) return { head: title.trim() };
  const arg = match[2]?.trim().replace(/^(['"`])([\s\S]*)\1$/, "$2");
  return { head: match[1] ?? title.trim(), ...(arg ? { arg } : {}) };
}

interface McpIdentity {
  readonly server?: string;
  readonly toolName: string;
}

/** Recognizes `mcp__server__tool`, `mcp.server.tool`, `kind: "mcp:server"`, and `server/tool`. */
function parseMcpIdentity(tool: ToolCard): McpIdentity | undefined {
  if (isProposalEcho(tool) || tool.kind === "propose_edit" || tool.kind === "query_local_mcp")
    return undefined;
  const title = tool.title.trim();
  const doubleUnderscore = /^mcp__([a-z0-9_-]+)__([a-z0-9_.:-]+)$/i.exec(title);
  if (doubleUnderscore) {
    return {
      server: doubleUnderscore[1] ?? "",
      toolName: doubleUnderscore[2] ?? title,
    };
  }
  const dotted = /^mcp\.([a-z0-9_-]+)\.([a-z0-9_.:-]+)$/i.exec(title);
  if (dotted) {
    return {
      server: dotted[1] ?? "",
      toolName: dotted[2] ?? title,
    };
  }
  const kindMatch = /^mcp(?::([a-z0-9_-]+))?$/i.exec(tool.kind.trim());
  if (kindMatch) {
    const serverFromKind = kindMatch[1];
    const slash = /^([a-z0-9][a-z0-9_-]{0,63})\/([a-z0-9][a-z0-9_.:-]{0,127})$/i.exec(title);
    if (slash) {
      return {
        server: serverFromKind ?? slash[1] ?? "",
        toolName: slash[2] ?? title,
      };
    }
    if (serverFromKind) {
      return {
        server: serverFromKind,
        toolName: title || serverFromKind,
      };
    }
    return { toolName: title || "mcp" };
  }
  if (
    (tool.kind === "other" || !tool.kind.trim()) &&
    !tool.locations.length &&
    !tool.command &&
    !tool.diffs?.length
  ) {
    const slash = /^([a-z0-9][a-z0-9_-]{0,63})\/([a-z0-9][a-z0-9_:-]{0,127})$/i.exec(title);
    const prefix = slash?.[1]?.toLowerCase() ?? "";
    if (slash && !WORKSPACE_DIR_PREFIXES.has(prefix)) {
      return {
        server: slash[1] ?? "",
        toolName: slash[2] ?? title,
      };
    }
  }
  return undefined;
}

function classifyName(name: string): ToolKind | undefined {
  if (!name) return undefined;
  if (COMMAND_NAMES.test(name)) return "execute";
  if (EDIT_NAMES.test(name)) return "edit";
  if (DELETE_NAMES.test(name)) return "delete";
  if (MOVE_NAMES.test(name)) return "move";
  if (WEB_NAMES.test(name)) return "fetch";
  if (SEARCH_NAMES.test(name)) return "search";
  if (READ_NAMES.test(name)) return "read";
  if (THINK_NAMES.test(name)) return "think";
  return undefined;
}

function isBareToolLabel(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return true;
  if (trimmed.toLowerCase() === UI_STRINGS.agent.toolCall.toLowerCase()) return true;
  if (classifyName(trimmed) !== undefined) return true;
  return /^mcp(?:__|\.)[a-z0-9_.:-]+$/i.test(trimmed);
}

export function displayToolKind(tool: ToolCard): ToolKind {
  if (tool.edit) return "edit";
  const rawKind = tool.kind.trim();
  const knownKind = Object.hasOwn(UI_STRINGS.agent.toolVerbs, rawKind)
    ? (rawKind as ToolKind)
    : undefined;
  // A file discovery call can be advertised as a read, without any readable file yet.
  if (
    (knownKind === "read" || knownKind === "other" || knownKind === undefined) &&
    (tool.discoveryPattern || fileDiscoveryPattern(tool.title))
  )
    return "search";
  if (knownKind && knownKind !== "other") return knownKind;

  // Preserve MCP connector calls as `other` verb ("Calling"/"Called") under `category: "mcp"`.
  if (parseMcpIdentity(tool)) return "other";

  const byKind = classifyName(rawKind);
  if (byKind) return byKind;

  if (tool.diffs?.length) return "edit";
  if (tool.command) return "execute";

  const { head } = splitCallTitle(tool.title);
  if (rawKind === "other" || rawKind === "") {
    const byTitle = classifyName(head);
    if (byTitle) return byTitle;
    if (argument(tool, "url") && !argument(tool, "filePath", "file_path", "path")) return "fetch";
    if (
      argument(tool, "old_string", "oldString", "new_string", "newString", "patch", "diff") !==
      undefined
    )
      return "edit";
  }

  if (argument(tool, "glob", "pattern", "regex") || /^search(?:ing|ed)?\b/i.test(tool.title))
    return "search";
  if (
    /^(?:read|reading)(?:\s|$)/i.test(tool.title) &&
    (tool.locations.length > 0 ||
      (rawKind === "other" && Boolean(argument(tool, "filePath", "file_path", "path"))))
  )
    return "read";
  return "other";
}

function categoryOf(kind: ToolKind, isMcp: boolean): UnifiedToolCategory {
  if (isMcp) return "mcp";
  switch (kind) {
    case "read":
      return "read";
    case "edit":
    case "delete":
    case "move":
      return "edit";
    case "execute":
      return "command";
    case "search":
      return "search";
    case "fetch":
      return "web";
    case "think":
      return "think";
    default:
      return "other";
  }
}

export function toolDiffs(tool: ToolCard): FileDiff[] {
  if (tool.diffs?.length) return tool.diffs;
  const edit = tool.edit;
  return edit ? [{ path: edit.path, oldText: edit.oldText, newText: edit.newText }] : [];
}

const REDUNDANT_DIFF_ARGS = new Set([
  "old_string",
  "oldString",
  "old_text",
  "oldText",
  "new_string",
  "newString",
  "new_text",
  "newText",
  "content",
  "patch",
  "diff",
]);

export function toolPresentation(tool: ToolCard): UnifiedToolPresentation {
  const mcp = parseMcpIdentity(tool);
  const kind = displayToolKind(tool);
  const category = categoryOf(kind, mcp !== undefined);
  const status = unifiedToolStatus(tool.status);
  const variant = toolVariant(kind);
  const title = tool.title.trim();
  const { head, arg: callArg } = splitCallTitle(title);
  const genericTitle =
    !title ||
    title.toLowerCase() === UI_STRINGS.agent.toolCall.toLowerCase() ||
    classifyName(title) !== undefined;
  const genericCommandTitle = genericTitle || COMMAND_NAMES.test(head);

  const rawPath =
    argument(tool, "filePath", "file_path", "path", "notebook_path") ??
    (kind === "read" || variant === "diff" ? callArg : undefined);
  const worktreePath = rawPath ? cleanWorktreePath(rawPath) : undefined;
  const line = positiveLine(argument(tool, "line", "offset", "start_line", "startLine"));
  const locations =
    kind === "read" &&
    !tool.locations.length &&
    !tool.truncated &&
    worktreePath &&
    isWorktreePath(worktreePath)
      ? [{ path: worktreePath, line }]
      : tool.locations;

  const diffs = variant === "diff" ? toolDiffs(tool) : [];
  const command =
    variant === "command"
      ? tool.command?.trim() || (genericCommandTitle ? (callArg ?? "") : title)
      : "";
  const pattern =
    kind === "search"
      ? (argument(
          tool,
          "pattern",
          "glob",
          "query",
          "regex",
          "searchTerm",
          "path",
          "directory",
        )?.trim() ??
        tool.discoveryPattern ??
        fileDiscoveryPattern(title) ??
        callArg)
      : undefined;
  const webTarget =
    kind === "fetch"
      ? (argument(tool, "url", "uri", "query", "q", "search_query")?.trim() ?? callArg)
      : undefined;

  const tense = tool.status === "running" ? 1 : tool.status === "done" ? 2 : 0;
  let verb: string = UI_STRINGS.agent.toolVerbs[kind][tense];
  let target = genericTitle ? "" : title;

  if (mcp) {
    target = mcp.server ? `${mcp.server} / ${mcp.toolName}` : mcp.toolName;
  } else if (kind === "execute") {
    target = command;
    if (tool.background && tool.status === "done") verb = UI_STRINGS.agent.inBackground;
    else if (!command && (tool.status === "pending" || tool.status === "running"))
      verb = UI_STRINGS.agent.preparingCommand;
  } else if (kind === "search") {
    target = pattern ?? target;
  } else if (kind === "fetch") {
    target = webTarget ?? locations[0]?.path ?? target;
  } else if (variant === "diff") {
    const distinctFiles = new Set(diffs.map((item) => item.path));
    const file = diffs[0]?.path ?? locations[0]?.path ?? worktreePath ?? rawPath;
    if (distinctFiles.size > 1) {
      verb = `${verb} ${uiText.fileCount(distinctFiles.size)}`;
      target = "";
    } else if (file) target = baseName(file);
  } else if (kind === "read") {
    target = locations[0]?.path ?? worktreePath ?? (rawPath ? baseName(rawPath) : "") ?? target;
  } else {
    target =
      locations[0]?.path ??
      (target ||
        (tool.kind.trim() &&
        tool.kind.trim() !== "other" &&
        !tool.kind.trim().startsWith("__") &&
        tool.kind !== "constructor"
          ? tool.kind.trim()
          : ""));
  }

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
  const detail = [
    ...new Set([tool.description, isBareToolLabel(title) ? undefined : title]),
  ].filter(
    (lineText): lineText is string =>
      !!lineText &&
      !repeat.has(lineText.toLowerCase()) &&
      !(pattern && fileDiscoveryPattern(lineText) === pattern),
  );

  const filteredArguments = (tool.arguments ?? []).filter(([key, value]) => {
    if (diffs.length > 0 && REDUNDANT_DIFF_ARGS.has(key)) return false;
    if (kind === "fetch" && value.trim() === target) return false;
    return true;
  });

  return {
    kind,
    category,
    status,
    variant,
    verb,
    target,
    ...(mcp?.server ? { mcpServer: mcp.server } : {}),
    detail,
    command,
    locations,
    diffs,
    arguments: filteredArguments,
  };
}
