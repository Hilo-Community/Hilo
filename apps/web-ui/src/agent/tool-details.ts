/** Retain display previews only, never arbitrary ACP payloads or binary content. */
export const TOOL_OUTPUT_LIMIT = 16 * 1024;
export const TOOL_INPUT_LIMIT = 4 * 1024;
export const TOOL_DETAILS_BUDGET = 640 * 1024;
/** A tool call can change several files; each side of a file is kept up to this many characters. */
export const TOOL_DIFF_FILES = 8;
export const TOOL_DIFF_TEXT = 32 * 1024;

/** One file changed by a tool, as the agent reported it (`oldText` is empty for a new file). */
export interface FileDiff {
  path: string;
  oldText: string;
  newText: string;
  /** The texts were cut at the display limit, so the diff shows only their start. */
  truncated?: boolean;
}
/** A path inside the worktree: nothing absolute, no drive, no way out of it. */
export function isWorktreePath(path: string): boolean {
  return (
    path.length > 0 &&
    !path.startsWith("/") &&
    !path.includes("\\") &&
    !path.includes(":") &&
    !path.split("/").includes("..")
  );
}

/** Strips a leading `./` prefix before checking whether a path stays inside the worktree. */
export function cleanWorktreePath(rawPath: string): string | undefined {
  const trimmed = rawPath.trim().replace(/^(?:\.\/)+/, "");
  return isWorktreePath(trimmed) ? trimmed : undefined;
}

/** Compatibility for agents that describe file discovery with a read kind. */
export function fileDiscoveryPattern(title: string): string | undefined {
  return /^(?:finding|found|find) files matching\s+(\S.*)$/i.exec(title.trim())?.[1];
}

export interface ToolDetails {
  command?: string;
  /** The agent's description of the call. */
  description?: string;
  discoveryPattern?: string;
  /** The command was moved to the background: it keeps running after the call returned. */
  background?: boolean;
  output?: string;
  arguments?: [string, string][];
  exitCode?: number;
  truncated?: boolean;
  diffs?: FileDiff[];
}
/** What one update adds to a tool: a replacement preview, and maybe more output as it runs. */
export interface ToolUpdate extends ToolDetails {
  /** Output produced since the last update (agents that stream a command's output send it). */
  delta?: string;
}
// Terminal escape sequences all start with the ESC control character, so the patterns need it.
// biome-ignore lint/suspicious/noControlCharactersInRegex: matching ESC is the point
const OSC_SEQUENCE = /\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g;
// biome-ignore lint/suspicious/noControlCharactersInRegex: matching ESC is the point
const CSI_SEQUENCE = /\u001b\[[0-?]*[ -/]*[@-~]/g;
// biome-ignore lint/suspicious/noControlCharactersInRegex: matching ESC is the point
const SHORT_SEQUENCE = /\u001b[@-Z\\-_]/g;
/** Terminal escape sequences (colors, cursor moves, titles): output is shown as plain text. */
export function stripTerminalEscapes(text: string): string {
  return text
    .replace(OSC_SEQUENCE, "")
    .replace(CSI_SEQUENCE, "")
    .replace(SHORT_SEQUENCE, "")
    .replace(/\r(?!\n)/g, "");
}
export function record(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

const MAX_JSON_INPUT = 64 * 1024;
const SHELL_WRAPPERS = new Set(["sh", "bash", "zsh", "dash", "ksh"]);

function parseInputRecord(rawInput: unknown): Record<string, unknown> {
  if (typeof rawInput === "string" && rawInput.length <= MAX_JSON_INPUT) {
    const trimmed = rawInput.trimStart();
    if (trimmed.startsWith("{")) {
      try {
        return record(JSON.parse(trimmed));
      } catch {
        return {};
      }
    }
  }
  return record(rawInput);
}

/** Unwraps `["bash", "-lc", "cargo test"]` or argv arrays from Codex/ACP shell calls. */
function normalizeCommandInput(value: unknown): string | undefined {
  if (typeof value === "string") return value;
  if (!Array.isArray(value) || !value.length) return undefined;
  const parts: string[] = [];
  for (const item of value.slice(0, 64)) {
    if (typeof item !== "string") return undefined;
    parts.push(item);
  }
  let offset = 0;
  if ((parts[0]?.split("/").at(-1) ?? "") === "env") offset = 1;
  const binary = (parts[offset]?.split("/").at(-1) ?? "").toLowerCase();
  const flag = parts[offset + 1] ?? "";
  if (
    SHELL_WRAPPERS.has(binary) &&
    /^-[a-z]*c[a-z]*$/i.test(flag) &&
    typeof parts[offset + 2] === "string" &&
    parts.length === offset + 3
  ) {
    return parts[offset + 2];
  }
  return parts.map((part) => (/\s/.test(part) ? `"${part.replace(/"/g, '\\"')}"` : part)).join(" ");
}

function boundedDiff(path: string, oldText: string, newText: string): FileDiff {
  const cut = oldText.length > TOOL_DIFF_TEXT || newText.length > TOOL_DIFF_TEXT;
  return {
    path,
    oldText: oldText.slice(0, TOOL_DIFF_TEXT),
    newText: newText.slice(0, TOOL_DIFF_TEXT),
    ...(cut ? { truncated: true } : {}),
  };
}

/** Parses Codex `*** Begin Patch` payloads and unified diffs into bounded worktree `FileDiff`s. */
export function parsePatchDiffs(patchText: string): { diffs: FileDiff[]; truncated: boolean } {
  const diffs: FileDiff[] = [];
  let truncated = false;
  const source =
    patchText.length > TOOL_DIFF_TEXT * 4 ? patchText.slice(0, TOOL_DIFF_TEXT * 4) : patchText;
  if (patchText.length > source.length) truncated = true;
  const lines = source.split(/\r?\n/);

  if (
    source.includes("*** Begin Patch") ||
    /^\*\*\*\s+(?:Update|Add|Delete)\s+File:/m.test(source)
  ) {
    let currentPath: string | undefined;
    let mode: "update" | "add" | "delete" = "update";
    let oldLines: string[] = [];
    let newLines: string[] = [];
    const flush = () => {
      if (!currentPath) return;
      if (diffs.length >= TOOL_DIFF_FILES) {
        truncated = true;
        currentPath = undefined;
        return;
      }
      diffs.push(boundedDiff(currentPath, oldLines.join("\n"), newLines.join("\n")));
      currentPath = undefined;
      oldLines = [];
      newLines = [];
    };
    for (const line of lines) {
      const header = /^\*\*\*\s+(Update|Add|Delete)\s+File:\s+(.+?)\s*$/.exec(line);
      if (header) {
        flush();
        mode = (header[1]?.toLowerCase() as "update" | "add" | "delete") ?? "update";
        currentPath = cleanWorktreePath(header[2] ?? "");
        continue;
      }
      const moved = /^\*\*\*\s+Move to:\s+(.+?)\s*$/.exec(line);
      if (moved && currentPath) {
        currentPath = cleanWorktreePath(moved[1] ?? "") ?? currentPath;
        continue;
      }
      if (line.startsWith("*** ")) {
        if (line.startsWith("*** End Patch")) flush();
        continue;
      }
      if (!currentPath || line.startsWith("@@")) continue;
      if (mode === "add") {
        newLines.push(line.startsWith("+") ? line.slice(1) : line);
      } else if (mode === "delete") {
        oldLines.push(line.startsWith("-") ? line.slice(1) : line);
      } else if (line.startsWith("+")) {
        newLines.push(line.slice(1));
      } else if (line.startsWith("-")) {
        oldLines.push(line.slice(1));
      } else if (line.startsWith(" ")) {
        oldLines.push(line.slice(1));
        newLines.push(line.slice(1));
      }
    }
    flush();
    return { diffs, truncated };
  }

  if (/^(?:diff --git |---\s+\S)/m.test(source) && /^\+\+\+\s+\S/m.test(source)) {
    let pendingOldPath: string | undefined;
    let currentPath: string | undefined;
    let inHunk = false;
    let oldLines: string[] = [];
    let newLines: string[] = [];
    const stripGitPrefix = (raw: string): string | undefined => {
      const token = raw.trim().split(/\t/)[0]?.trim() ?? "";
      if (!token || token === "/dev/null") return undefined;
      return cleanWorktreePath(token.replace(/^[ab]\//, ""));
    };
    const flush = () => {
      if (!currentPath) return;
      if (diffs.length >= TOOL_DIFF_FILES) {
        truncated = true;
        currentPath = undefined;
        return;
      }
      diffs.push(boundedDiff(currentPath, oldLines.join("\n"), newLines.join("\n")));
      currentPath = undefined;
      oldLines = [];
      newLines = [];
      inHunk = false;
    };
    for (const line of lines) {
      if (line.startsWith("diff --git ")) {
        flush();
        pendingOldPath = undefined;
        continue;
      }
      if (line.startsWith("--- ")) {
        flush();
        pendingOldPath = stripGitPrefix(line.slice(4));
        continue;
      }
      if (line.startsWith("+++ ")) {
        currentPath = stripGitPrefix(line.slice(4)) ?? pendingOldPath;
        pendingOldPath = undefined;
        inHunk = false;
        continue;
      }
      if (line.startsWith("@@")) {
        inHunk = currentPath !== undefined;
        continue;
      }
      if (!inHunk || !currentPath || line.startsWith("\\ No newline")) continue;
      if (line.startsWith("+")) newLines.push(line.slice(1));
      else if (line.startsWith("-")) oldLines.push(line.slice(1));
      else if (line.startsWith(" ")) {
        oldLines.push(line.slice(1));
        newLines.push(line.slice(1));
      }
    }
    flush();
  }
  return { diffs, truncated };
}

const WRITE_TOOL_NAMES = /^(?:write|write[-_]?file|create[-_]?file|overwrite[-_]?file)$/i;

function structuredInputDiffs(
  update: Record<string, unknown>,
  input: Record<string, unknown>,
): { diffs: FileDiff[]; truncated: boolean } {
  const rawPath = input.file_path ?? input.filePath ?? input.path ?? input.notebook_path;
  const path = typeof rawPath === "string" ? cleanWorktreePath(rawPath) : undefined;
  if (path) {
    const oldStr = input.old_string ?? input.oldString ?? input.old_text ?? input.oldText;
    const newStr = input.new_string ?? input.newString ?? input.new_text ?? input.newText;
    if (typeof oldStr === "string" && typeof newStr === "string") {
      const diff = boundedDiff(path, oldStr, newStr);
      return { diffs: [diff], truncated: diff.truncated === true };
    }
    if (Array.isArray(input.edits) && input.edits.length > 0) {
      const diffs: FileDiff[] = [];
      let truncated = input.edits.length > TOOL_DIFF_FILES;
      for (const entry of input.edits.slice(0, TOOL_DIFF_FILES)) {
        const item = record(entry);
        const itemOld = item.old_string ?? item.oldString ?? item.old_text ?? item.oldText;
        const itemNew = item.new_string ?? item.newString ?? item.new_text ?? item.newText;
        if (typeof itemOld === "string" && typeof itemNew === "string") {
          const diff = boundedDiff(path, itemOld, itemNew);
          if (diff.truncated) truncated = true;
          diffs.push(diff);
        }
      }
      if (diffs.length) return { diffs, truncated };
    }
    const kindHint = typeof update.kind === "string" ? update.kind.trim() : "";
    const titleHint = typeof update.title === "string" ? update.title.trim() : "";
    if (
      typeof input.content === "string" &&
      oldStr === undefined &&
      (WRITE_TOOL_NAMES.test(kindHint) || WRITE_TOOL_NAMES.test(titleHint))
    ) {
      const diff = boundedDiff(path, "", input.content);
      return { diffs: [diff], truncated: diff.truncated === true };
    }
  }
  const patchCandidate =
    input.patch ??
    input.diff ??
    (typeof update.rawInput === "string" ? update.rawInput : undefined) ??
    (typeof input.input === "string" ? input.input : undefined);
  if (typeof patchCandidate === "string" && patchCandidate.length > 0) {
    return parsePatchDiffs(patchCandidate);
  }
  return { diffs: [], truncated: false };
}

/** ACP tool content is a replacement snapshot; omitted fields keep the previous preview. */
export function toolDetails(update: Record<string, unknown>): ToolUpdate {
  const details: ToolUpdate = {};
  if (typeof update.title === "string") {
    const pattern = fileDiscoveryPattern(update.title);
    if (pattern) details.discoveryPattern = pattern.slice(0, TOOL_INPUT_LIMIT);
  }
  const input = parseInputRecord(update.rawInput);
  const output = record(update.rawOutput);
  const command = normalizeCommandInput(input.command ?? input.cmd ?? input.argv ?? update.command);
  if (typeof command === "string" && command.length > 0) {
    details.command = command.slice(0, TOOL_INPUT_LIMIT);
    if (command.length > TOOL_INPUT_LIMIT) details.truncated = true;
  }
  const rawDescription = input.description ?? input.justification ?? input.explanation;
  if (typeof rawDescription === "string" && rawDescription.trim())
    details.description = rawDescription.trim().replace(/\s+/g, " ").slice(0, 200);
  if (update.rawInput !== undefined) {
    let remaining = TOOL_INPUT_LIMIT;
    details.arguments = [];
    for (const key of Object.keys(input).slice(0, 24)) {
      const value = input[key];
      if (typeof value === "object" && value !== null) continue;
      if (["path", "filePath", "file_path"].includes(key) && typeof value !== "string") continue;
      const name = key.slice(0, Math.min(128, remaining));
      remaining -= name.length;
      const text = String(value).slice(0, remaining);
      remaining -= text.length;
      details.arguments.push([name, text]);
      if (remaining <= 0) {
        details.truncated = true;
        break;
      }
    }
  }
  if (output.truncated === true) details.truncated = true;
  const code =
    output.exitCode ??
    output.exit_code ??
    record(output.exitStatus).exitCode ??
    record(output.exitStatus).exit_code ??
    record(output.metadata).exit_code ??
    update.exitCode;
  if (typeof code === "number" && Number.isSafeInteger(code)) details.exitCode = code;
  let text = "";
  let hasText = false;
  const append = (value: unknown) => {
    if (typeof value !== "string") return;
    const clean = value.includes("\u001b") ? stripTerminalEscapes(value) : value;
    hasText = true;
    const available = Math.max(0, TOOL_OUTPUT_LIMIT - text.length);
    if (clean.length > available) details.truncated = true;
    text += clean.slice(0, available);
  };
  if (Array.isArray(update.content)) {
    for (const block of update.content.slice(0, 128)) {
      const item = record(block);
      const content = record(item.content);
      if (item.type === "content" && content.type === "text") {
        if (hasText) append("\n");
        append(content.text);
      } else if (item.type === "text" && typeof item.text === "string") {
        if (hasText) append("\n");
        append(item.text);
      }
    }
    if (update.content.length > 128) details.truncated = true;
    // Edits come as one diff per file: old and new text, which the card shows as a diff.
    const diffs: FileDiff[] = [];
    for (const block of update.content.slice(0, 128)) {
      const item = record(block);
      const path = typeof item.path === "string" ? cleanWorktreePath(item.path) : undefined;
      if (item.type !== "diff" || !path) continue;
      if (typeof item.newText !== "string") continue;
      if (diffs.length >= TOOL_DIFF_FILES) {
        details.truncated = true;
        break;
      }
      const oldText = typeof item.oldText === "string" ? item.oldText : "";
      diffs.push(boundedDiff(path, oldText, item.newText));
    }
    if (diffs.length) details.diffs = diffs;
  }
  if (!details.diffs?.length) {
    const inferred = structuredInputDiffs(update, input);
    if (inferred.diffs.length) {
      details.diffs = inferred.diffs;
      if (inferred.truncated) details.truncated = true;
    }
  }
  if (!hasText) {
    if (typeof update.rawOutput === "string") append(update.rawOutput);
    else {
      append(output.stdout ?? output.output ?? output.result ?? output.text);
      if (!hasText && Array.isArray(output.content)) {
        for (const block of output.content.slice(0, 128)) {
          const item = record(block);
          if (item.type === "text" && typeof item.text === "string") {
            if (hasText) append("\n");
            append(item.text);
          }
        }
      }
      if (typeof output.stderr === "string") {
        if (hasText) append("\n");
        append(output.stderr);
      }
    }
  }
  if (hasText) details.output = text;
  // Claude moves a long command to the background and answers at once: it is not finished.
  if (hasText && BACKGROUND_NOTICE.test(text)) details.background = true;
  // Streaming agents put the output of a running command in `_meta`, a chunk at a time.
  const meta = record(update._meta);
  const chunk = record(meta.terminal_output_delta ?? meta.terminal_output);
  if (!hasText && typeof chunk.data === "string") {
    details.delta = stripTerminalEscapes(chunk.data.slice(0, TOOL_OUTPUT_LIMIT));
    if (chunk.data.length > TOOL_OUTPUT_LIMIT) details.truncated = true;
  }
  const exit = record(meta.terminal_exit);
  if (typeof exit.exit_code === "number" && Number.isSafeInteger(exit.exit_code))
    details.exitCode = exit.exit_code;
  return details;
}
/** What Claude's terminal tool answers when it moves a command to the background. */
const BACKGROUND_NOTICE = /^(?:`{3}\w*\n)?Command running in background with ID:/;
export function detailsSize(details: ToolDetails): number {
  return (
    (details.command?.length ?? 0) +
    (details.description?.length ?? 0) +
    (details.discoveryPattern?.length ?? 0) +
    (details.output?.length ?? 0) +
    (details.arguments?.reduce((sum, [key, value]) => sum + key.length + value.length, 0) ?? 0) +
    (details.diffs?.reduce(
      (sum, file) => sum + file.path.length + file.oldText.length + file.newText.length,
      0,
    ) ?? 0)
  );
}

/** Drop excess previews without dropping tool lifecycle updates. */
export function fitDetails<T extends ToolDetails>(details: T, available: number): T {
  if (detailsSize(details) <= available) return details;
  let remaining = Math.max(0, available);
  const next = { ...details, truncated: true };
  next.command = (details.command ?? "").slice(0, remaining);
  remaining -= next.command.length;
  if (details.diffs) {
    // A file is shown whole or not at all: half a file would read as a different change.
    next.diffs = [];
    for (const file of details.diffs) {
      const size = file.path.length + file.oldText.length + file.newText.length;
      if (size > remaining) break;
      next.diffs.push(file);
      remaining -= size;
    }
  }
  next.arguments = [];
  for (const [key, value] of details.arguments ?? []) {
    if (key.length > remaining) break;
    const text = value.slice(0, remaining - key.length);
    next.arguments.push([key, text]);
    remaining -= key.length + text.length;
  }
  if (details.discoveryPattern !== undefined) {
    next.discoveryPattern = details.discoveryPattern.slice(0, remaining);
    remaining -= next.discoveryPattern.length;
  }
  if (details.description !== undefined) {
    next.description = details.description.slice(0, remaining);
    remaining -= next.description.length;
  }
  next.output = (details.output ?? "").slice(0, remaining);
  return next;
}
