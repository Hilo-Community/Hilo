/**
 * Code blocks of a rendered message: syntax colours from Shiki (the grammars and themes VS Code
 * uses) and the header's Copy button.
 *
 * - Shiki runs with its JavaScript regex engine: the app's CSP allows no WebAssembly.
 * - Grammars load on demand, the first time a language is shown. Only the languages listed in
 *   `GRAMMARS` are shipped: importing Shiki's whole catalogue would put some 230 grammars (tens of
 *   megabytes) in the app, most of them never shown. Other languages are shown plain.
 * - Shiki's HTML is never inserted: the spans are built here from its tokens, the text escaped and
 *   each colour checked to be a hex value, so a message can still only produce the markup the
 *   Markdown renderer allows.
 * - Colouring happens on the painted DOM, after the message is shown: results are cached by
 *   language and source, so a streaming message that repaints keeps its colours without flicker.
 */
import type { HighlighterCore, LanguageRegistration, ThemedTokenWithVariants } from "shiki/core";
import { UI_STRINGS } from "./ui-strings.js";

/** Longer code is shown plain: tokenizing it would hold the UI thread. */
const MAX_CODE_CHARS = 20_000;
const MAX_CACHE = 300;
const HEX = /^#[0-9a-f]{3,8}$/i;

type GrammarModule = Promise<{ default: LanguageRegistration[] }>;

/**
 * The grammars the app ships, by Shiki name. Each import is written out so that the bundler emits
 * a chunk for these and nothing else.
 */
const GRAMMARS: Record<string, () => GrammarModule> = {
  astro: () => import("shiki/langs/astro.mjs"),
  bat: () => import("shiki/langs/bat.mjs"),
  c: () => import("shiki/langs/c.mjs"),
  clojure: () => import("shiki/langs/clojure.mjs"),
  cmake: () => import("shiki/langs/cmake.mjs"),
  cpp: () => import("shiki/langs/cpp.mjs"),
  csharp: () => import("shiki/langs/csharp.mjs"),
  css: () => import("shiki/langs/css.mjs"),
  dart: () => import("shiki/langs/dart.mjs"),
  diff: () => import("shiki/langs/diff.mjs"),
  dockerfile: () => import("shiki/langs/dockerfile.mjs"),
  dotenv: () => import("shiki/langs/dotenv.mjs"),
  elixir: () => import("shiki/langs/elixir.mjs"),
  erlang: () => import("shiki/langs/erlang.mjs"),
  fsharp: () => import("shiki/langs/fsharp.mjs"),
  glsl: () => import("shiki/langs/glsl.mjs"),
  go: () => import("shiki/langs/go.mjs"),
  graphql: () => import("shiki/langs/graphql.mjs"),
  groovy: () => import("shiki/langs/groovy.mjs"),
  haskell: () => import("shiki/langs/haskell.mjs"),
  hcl: () => import("shiki/langs/hcl.mjs"),
  html: () => import("shiki/langs/html.mjs"),
  ini: () => import("shiki/langs/ini.mjs"),
  java: () => import("shiki/langs/java.mjs"),
  javascript: () => import("shiki/langs/javascript.mjs"),
  json: () => import("shiki/langs/json.mjs"),
  json5: () => import("shiki/langs/json5.mjs"),
  jsonc: () => import("shiki/langs/jsonc.mjs"),
  jsx: () => import("shiki/langs/jsx.mjs"),
  julia: () => import("shiki/langs/julia.mjs"),
  kotlin: () => import("shiki/langs/kotlin.mjs"),
  latex: () => import("shiki/langs/latex.mjs"),
  less: () => import("shiki/langs/less.mjs"),
  lua: () => import("shiki/langs/lua.mjs"),
  makefile: () => import("shiki/langs/makefile.mjs"),
  markdown: () => import("shiki/langs/markdown.mjs"),
  mdx: () => import("shiki/langs/mdx.mjs"),
  nginx: () => import("shiki/langs/nginx.mjs"),
  nix: () => import("shiki/langs/nix.mjs"),
  "objective-c": () => import("shiki/langs/objective-c.mjs"),
  ocaml: () => import("shiki/langs/ocaml.mjs"),
  perl: () => import("shiki/langs/perl.mjs"),
  php: () => import("shiki/langs/php.mjs"),
  powershell: () => import("shiki/langs/powershell.mjs"),
  prisma: () => import("shiki/langs/prisma.mjs"),
  proto: () => import("shiki/langs/proto.mjs"),
  python: () => import("shiki/langs/python.mjs"),
  r: () => import("shiki/langs/r.mjs"),
  regexp: () => import("shiki/langs/regexp.mjs"),
  ruby: () => import("shiki/langs/ruby.mjs"),
  rust: () => import("shiki/langs/rust.mjs"),
  scala: () => import("shiki/langs/scala.mjs"),
  scss: () => import("shiki/langs/scss.mjs"),
  shellscript: () => import("shiki/langs/shellscript.mjs"),
  solidity: () => import("shiki/langs/solidity.mjs"),
  sql: () => import("shiki/langs/sql.mjs"),
  svelte: () => import("shiki/langs/svelte.mjs"),
  swift: () => import("shiki/langs/swift.mjs"),
  terraform: () => import("shiki/langs/terraform.mjs"),
  toml: () => import("shiki/langs/toml.mjs"),
  tsx: () => import("shiki/langs/tsx.mjs"),
  typescript: () => import("shiki/langs/typescript.mjs"),
  vim: () => import("shiki/langs/vim.mjs"),
  vue: () => import("shiki/langs/vue.mjs"),
  wgsl: () => import("shiki/langs/wgsl.mjs"),
  xml: () => import("shiki/langs/xml.mjs"),
  yaml: () => import("shiki/langs/yaml.mjs"),
  zig: () => import("shiki/langs/zig.mjs"),
};

/** Fence names that mean one of `GRAMMARS` (Shiki's own aliases, and a few common spellings). */
const ALIASES: Record<string, string> = {
  bash: "shellscript",
  batch: "bat",
  "c#": "csharp",
  "c++": "cpp",
  cjs: "javascript",
  clj: "clojure",
  cmd: "bat",
  console: "shellscript",
  cs: "csharp",
  cts: "typescript",
  docker: "dockerfile",
  env: "dotenv",
  erl: "erlang",
  "f#": "fsharp",
  fs: "fsharp",
  golang: "go",
  gql: "graphql",
  hs: "haskell",
  jl: "julia",
  js: "javascript",
  kt: "kotlin",
  kts: "kotlin",
  make: "makefile",
  md: "markdown",
  mjs: "javascript",
  mts: "typescript",
  objc: "objective-c",
  patch: "diff",
  properties: "ini",
  protobuf: "proto",
  ps: "powershell",
  ps1: "powershell",
  pwsh: "powershell",
  py: "python",
  rb: "ruby",
  regex: "regexp",
  rs: "rust",
  sh: "shellscript",
  shell: "shellscript",
  tex: "latex",
  tf: "terraform",
  tfvars: "terraform",
  ts: "typescript",
  vimscript: "vim",
  yml: "yaml",
  zsh: "shellscript",
};

/** The Shiki name of a fence's language, or null when the app ships no grammar for it. */
export function grammarName(lang: string): string | null {
  const name = ALIASES[lang] ?? lang;
  return Object.hasOwn(GRAMMARS, name) ? name : null;
}

const cache = new Map<string, string>();
const pendingHighlights = new WeakMap<HTMLElement, string>();
let highlighter: Promise<HighlighterCore> | undefined;
const languages = new Map<string, Promise<boolean>>();

/** Off under the unit tests (a test turns it on), where loading grammars would only slow them. */
let enabled = !(globalThis as { process?: { env?: Record<string, string | undefined> } }).process
  ?.env?.VITEST;

export function setCodeHighlighting(on: boolean): void {
  enabled = on;
}

function escapeHtml(raw: string): string {
  return raw.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}

/** The inner HTML of a `<code>`: one span per token, its colours for both app themes. */
export function tokensToHtml(lines: ThemedTokenWithVariants[][]): string {
  return lines
    .map((line) =>
      line
        .map((token) => {
          const dark = token.variants.dark?.color;
          const light = token.variants.light?.color;
          const font = token.variants.dark?.fontStyle ?? 0;
          const style = [
            dark && HEX.test(dark) ? `--shiki-dark:${dark}` : "",
            light && HEX.test(light) ? `--shiki-light:${light}` : "",
            font > 0 && font & 1 ? "font-style:italic" : "",
            font > 0 && font & 2 ? "font-weight:600" : "",
          ]
            .filter(Boolean)
            .join(";");
          const text = escapeHtml(token.content);
          return style ? `<span style="${style}">${text}</span>` : text;
        })
        .join(""),
    )
    .join("\n");
}

function loadHighlighter(): Promise<HighlighterCore> {
  highlighter ??= Promise.all([import("shiki/core"), import("shiki/engine/javascript")]).then(
    ([{ createHighlighterCore }, { createJavaScriptRegexEngine }]) =>
      createHighlighterCore({
        // Written out, like the grammars, so that only these two themes are bundled.
        themes: [import("shiki/themes/github-dark.mjs"), import("shiki/themes/github-light.mjs")],
        langs: [],
        engine: createJavaScriptRegexEngine(),
      }),
  );
  return highlighter;
}

/** Loads the grammar named `name` (one of `GRAMMARS`) once. */
function loadLanguage(core: HighlighterCore, name: string): Promise<boolean> {
  let loading = languages.get(name);
  if (!loading) {
    const grammar = GRAMMARS[name];
    loading = grammar ? core.loadLanguage(grammar()).then(() => true) : Promise.resolve(false);
    loading.catch(() => languages.delete(name));
    languages.set(name, loading);
  }
  return loading;
}

/** The coloured inner HTML of `source`, or null when the language is unknown. */
export async function highlightCode(lang: string, source: string): Promise<string | null> {
  const key = `${lang}\u0000${source}`;
  const hit = cache.get(key);
  if (hit !== undefined) return hit;
  const name = grammarName(lang);
  if (name === null) return null;
  const core = await loadHighlighter();
  if (!(await loadLanguage(core, name))) return null;
  const html = tokensToHtml(
    core.codeToTokensWithThemes(source.replace(/\n$/, ""), {
      lang: name,
      themes: { dark: "github-dark", light: "github-light" },
    }),
  );
  if (cache.size >= MAX_CACHE) cache.delete(cache.keys().next().value as string);
  cache.set(key, html);
  return html;
}

/** The older copy path, for a web view that refuses the Clipboard API. */
function copyWithSelection(doc: Document, text: string): boolean {
  const area = doc.createElement("textarea");
  area.value = text;
  area.setAttribute("readonly", "");
  area.style.cssText = "position:fixed;top:0;left:0;opacity:0;pointer-events:none";
  doc.body.append(area);
  area.select();
  try {
    return doc.execCommand("copy");
  } catch {
    return false;
  } finally {
    area.remove();
  }
}

/** Puts `text` on the clipboard: the Clipboard API, or the older path when it is refused. */
export function writeClipboard(doc: Document, text: string): Promise<boolean> {
  const fallback = () => copyWithSelection(doc, text);
  const clipboard = doc.defaultView?.navigator.clipboard;
  if (!clipboard) return Promise.resolve(fallback());
  return clipboard.writeText(text).then(() => true, fallback);
}

function copy(button: HTMLElement): void {
  const text = button.closest(".hilo-code")?.querySelector("code")?.textContent ?? "";
  void writeClipboard(button.ownerDocument, text).then((copied) => {
    if (!copied) return;
    button.textContent = UI_STRINGS.code.copied;
    button.dataset.copied = "";
    setTimeout(() => {
      button.textContent = UI_STRINGS.code.copy;
      delete button.dataset.copied;
    }, 1500);
  });
}

/** Colours the code blocks under `root` and wires their Copy buttons (once per root). */
export function enhanceCodeBlocks(root: HTMLElement, deferred?: readonly Node[]): void {
  if (root.dataset.hiloCode === undefined) {
    root.dataset.hiloCode = "";
    root.addEventListener("click", (event) => {
      const button = (event.target as Element | null)?.closest<HTMLElement>(".hilo-code-copy");
      if (button && root.contains(button)) copy(button);
    });
  }
  if (!enabled) return;
  for (const code of root.querySelectorAll<HTMLElement>(".hilo-code pre[data-lang] > code")) {
    if (code.dataset.highlighted !== undefined || deferred?.some((node) => node.contains(code)))
      continue;
    const lang = (code.parentElement?.dataset.lang ?? "").toLowerCase();
    const source = code.textContent ?? "";
    if (!lang || !source.trim() || source.length > MAX_CODE_CHARS) continue;
    const hit = cache.get(`${lang}\u0000${source}`);
    if (hit !== undefined) {
      code.innerHTML = hit;
      code.dataset.highlighted = "";
      continue;
    }
    if (pendingHighlights.get(code) === source) continue;
    pendingHighlights.set(code, source);
    void highlightCode(lang, source)
      .then((html) => {
        // Streaming may have replaced or grown the block since: only the same text is coloured.
        if (html !== null && root.contains(code) && code.textContent === source) {
          code.innerHTML = html;
          code.dataset.highlighted = "";
        }
      })
      .catch(() => undefined)
      .finally(() => {
        if (pendingHighlights.get(code) === source) pendingHighlights.delete(code);
      });
  }
}
