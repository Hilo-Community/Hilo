import { browserStorage } from "./ui-preferences.js";

export interface CodePreferences {
  readonly partialAccept: boolean;
  readonly suggestInComments: boolean;
  /** Comma-separated globs of files that get no suggestions. */
  readonly ignoredFiles: string;
}

export const CODE_PREFERENCES_KEY = "hilo.settings.code.v1";
const DEFAULTS: CodePreferences = {
  partialAccept: false,
  suggestInComments: true,
  ignoredFiles: "",
};

/** Read fresh each time: the Settings window writes it from another document. */
export function readCodePreferences(doc: Document): CodePreferences {
  try {
    const data = JSON.parse(browserStorage(doc)?.getItem(CODE_PREFERENCES_KEY) ?? "null");
    return {
      partialAccept: data?.partialAccept === true,
      suggestInComments: data?.suggestInComments !== false,
      ignoredFiles: typeof data?.ignoredFiles === "string" ? data.ignoredFiles.slice(0, 2000) : "",
    };
  } catch {
    return DEFAULTS;
  }
}

export function saveCodePreferences(doc: Document, next: CodePreferences): void {
  try {
    browserStorage(doc)?.setItem(CODE_PREFERENCES_KEY, JSON.stringify(next));
  } catch {
    /* The choice still applies while Settings stays open. */
  }
}

/**
 * Whether `path` matches one of the globs: `*` stays inside a folder, `**` crosses folders, and a
 * pattern without a slash matches the file name anywhere.
 */
export function matchesIgnored(path: string, patterns: string): boolean {
  return patterns
    .split(",")
    .map((pattern) => pattern.trim())
    .filter(Boolean)
    .some((pattern) => {
      const source = pattern
        .replace(/[.+^${}()|[\]\\]/g, "\\$&")
        .replace(/\*\*\/|\*\*|\*|\?/g, (token) =>
          token === "**/" ? "(?:.*/)?" : token === "**" ? ".*" : token === "*" ? "[^/]*" : "[^/]",
        );
      const target = pattern.includes("/") ? path : (path.split("/").at(-1) ?? path);
      return new RegExp(`^${source}$`).test(target);
    });
}
