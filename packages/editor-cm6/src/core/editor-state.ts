import {
  autocompletion,
  closeBrackets,
  closeBracketsKeymap,
  completionKeymap,
} from "@codemirror/autocomplete";
import { defaultKeymap, history, historyKeymap, indentWithTab } from "@codemirror/commands";
import { indentUnit } from "@codemirror/language";
import { search, searchKeymap } from "@codemirror/search";
import { Compartment, EditorState, type Extension } from "@codemirror/state";
import { EditorView, showPanel } from "@codemirror/view";
import {
  drawSelection,
  dropCursor,
  highlightActiveLine,
  highlightActiveLineGutter,
  highlightSpecialChars,
  keymap,
  lineNumbers,
  rectangularSelection,
} from "@codemirror/view";

import { breakpointKeyBindings, hiloBreakpoints } from "../features/breakpoints.js";
import {
  type EditorRangeDecoration,
  hiloStateDecorations,
  setHiloDecorationsEffect,
} from "../features/decorations.js";
import { hiloDiagnostics } from "../features/diagnostics.js";
import type { LanguageFeatureClient } from "../features/language-features.js";
import {
  type Cm6TranslatedKeybinding,
  type KeymapPresetId,
  createKeymapCompartmentExtension,
} from "../features/onboarding-vsix.js";
import { scopeGuides } from "../features/scope-guides.js";
import {
  type DeclarativeVsixTheme,
  createThemeCompartmentExtension,
} from "../theme/editor-theme.js";
import { createLezerHighlightingExtensions } from "./languages.js";
import { highlightSelectedLineGutter, textOnlySelection } from "./selection.js";

const wrap = new Compartment();

export interface EditorStateRecipe {
  readonly large: boolean;
  readonly historyCompartment: Compartment;
  readonly languageCompartment: Compartment;
  readonly keymapCompartment: Compartment;
  readonly themeCompartment: Compartment;
  readonly activeKeymapPreset: KeymapPresetId;
  readonly customKeybindings: readonly Cm6TranslatedKeybinding[];
  readonly activeTheme: DeclarativeVsixTheme;
  readonly languageFeatures: LanguageFeatureClient;
  readonly inlineCompletion: Extension;
  readonly hostDeltaSync: Extension;
  onKeyCommand(command: string): boolean;
}

// Check only on open so edits never scan the entire document.
export function largeFileMode(text: string): boolean {
  const maxBytes = 5 * 1024 * 1024;
  if (text.length > maxBytes) return true;
  if (text.length > maxBytes / 3 && new TextEncoder().encode(text).length > maxBytes) return true;
  let lines = 1;
  for (const _ of text.matchAll(/\r\n?|\n/g)) {
    if (++lines > 50_000) return true;
  }
  return false;
}

export function documentExtensions(
  documentId: string,
  large: boolean,
  language: LanguageFeatureClient,
  inline: Extension,
): Extension {
  if (large)
    return showPanel.of((view) => {
      const dom = view.dom.ownerDocument.createElement("div");
      dom.className = "hilo-large-file";
      dom.setAttribute("role", "status");
      dom.textContent = "Large file · Syntax highlighting and language services paused";
      return { dom, top: true };
    });
  return [
    createLezerHighlightingExtensions(documentId),
    scopeGuides(),
    autocompletion({ override: [language.completionSource] }),
    inline,
    keymap.of(language.keyBindings()),
  ];
}

export function createEditorState(
  recipe: EditorStateRecipe,
  documentId: string,
  initialContent: string,
  initialDecorations: readonly EditorRangeDecoration[],
): EditorState {
  const baseState = EditorState.create({
    doc: initialContent,
    extensions: [
      EditorState.tabSize.of(2),
      indentUnit.of("  "),
      ...hiloStateDecorations(),
      hiloDiagnostics(),
      hiloBreakpoints(),
      highlightSelectedLineGutter(),
      textOnlySelection(),
      lineNumbers({
        formatNumber: (lineNo) => String(lineNo).padStart(4, " "),
      }),
      highlightActiveLineGutter(),
      highlightSpecialChars(),
      recipe.historyCompartment.of(history()),
      wrap.of([]),
      drawSelection(),
      dropCursor(),
      EditorState.allowMultipleSelections.of(true),
      rectangularSelection(),
      closeBrackets(),
      highlightActiveLine(),
      search({ top: true }),
      keymap.of([
        ...searchKeymap,
        {
          key: "Alt-z",
          run(view) {
            view.dispatch({
              effects: wrap.reconfigure(view.lineWrapping ? [] : EditorView.lineWrapping),
            });
            return true;
          },
        },
        ...breakpointKeyBindings,
        ...closeBracketsKeymap,
        ...completionKeymap,
        ...defaultKeymap,
        ...historyKeymap,
        indentWithTab,
      ]),
      recipe.languageCompartment.of(
        documentExtensions(
          documentId,
          recipe.large,
          recipe.languageFeatures,
          recipe.inlineCompletion,
        ),
      ),
      createKeymapCompartmentExtension(
        recipe.keymapCompartment,
        recipe.activeKeymapPreset,
        recipe.customKeybindings,
        recipe.onKeyCommand,
      ),
      createThemeCompartmentExtension(recipe.themeCompartment, recipe.activeTheme),
      recipe.hostDeltaSync,
    ],
  });

  if (initialDecorations.length === 0) {
    return baseState;
  }

  return baseState.update({
    effects: setHiloDecorationsEffect.of(initialDecorations),
  }).state;
}
