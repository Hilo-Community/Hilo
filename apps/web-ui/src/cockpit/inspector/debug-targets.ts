/** What a debug session runs; paths are relative to the workspace. */
export type DebugTarget =
  | { readonly kind: "file"; readonly path: string; readonly args?: readonly string[] }
  | { readonly kind: "npmScript"; readonly package: string; readonly script: string };

/** When the program pauses on a thrown exception. */
export interface ExceptionBreakpoints {
  /** Every exception, caught or not. */
  readonly caught: boolean;
  readonly uncaught: boolean;
}

/** What the run bar is set to: the file shown in the editor, or a script of `package.json`. */
export type TargetChoice =
  | { readonly kind: "currentFile" }
  | { readonly kind: "npmScript"; readonly script: string };

export const ROOT_PACKAGE = "package.json";

/** Script names of a `package.json` (untrusted text); names npm would read as options are left out. */
export function npmScripts(packageJson: string): string[] {
  let parsed: unknown;
  try {
    parsed = JSON.parse(packageJson);
  } catch {
    return [];
  }
  const scripts =
    typeof parsed === "object" && parsed !== null
      ? (parsed as Record<string, unknown>).scripts
      : undefined;
  if (typeof scripts !== "object" || scripts === null) return [];
  return Object.entries(scripts as Record<string, unknown>)
    .filter(([name, command]) => typeof command === "string" && name && !name.startsWith("-"))
    .map(([name]) => name);
}

/** The session to start for a choice, or null when the current file is chosen and none is shown. */
export function resolveTarget(
  choice: TargetChoice,
  currentFile: string | null,
): DebugTarget | null {
  if (choice.kind === "npmScript") {
    return { kind: "npmScript", package: ROOT_PACKAGE, script: choice.script };
  }
  return currentFile ? { kind: "file", path: currentFile } : null;
}

/** Workspace path of an absolute adapter path, or null when it is outside the workspace. */
export function workspacePath(path: string, root: string): string | null {
  if (!root || !path.startsWith(`${root}/`)) return null;
  return path.slice(root.length + 1);
}
