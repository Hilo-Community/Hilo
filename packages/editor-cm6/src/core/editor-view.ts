import { snippet as insertSnippet } from "@codemirror/autocomplete";
import { history } from "@codemirror/commands";

import {
  Annotation,
  EditorSelection as CmSelection,
  Compartment,
  Transaction,
} from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import {
  CONTRACT_SCHEMA_VERSION,
  type DocumentDiagnostics,
  type EditorSnapshot,
  type EditorTransaction,
  type TextChange,
  type TransactionOrigin,
} from "@hilo/protocol-types";
import {
  type BinaryIpcChannel,
  decodeEditorSnapshotBinary,
  encodeEditorTransactionBinary,
} from "../bridge/binary-ipc.js";
import {
  breakpointLines,
  breakpointsField,
  executionLineNumber,
  setBreakpointsEffect,
  setExecutionLineEffect,
} from "../features/breakpoints.js";
import {
  type EditorRangeDecoration,
  hiloStateField,
  setHiloDecorationsEffect,
  suppressLocalInvalidationAnnotation,
} from "../features/decorations.js";
import {
  type DiagnosticsApplyResult,
  type EditorDiagnostic,
  RevisionHistory,
  clearDiagnosticsEffect,
  diagnosticsField,
  diagnosticsFromBatch,
  setSourceDiagnosticsEffect,
} from "../features/diagnostics.js";
import {
  InlineCompletionClient,
  type InlineCompletionOptions,
  type InlineCompletionProvider,
} from "../features/inline-completion.js";
import {
  LanguageFeatureClient,
  type LanguageFeatureProvider,
  type NavigateToLocation,
} from "../features/language-features.js";
import {
  type Cm6TranslatedKeybinding,
  type DeclarativeVsixBundle,
  type DeclarativeVsixSnippet,
  KEYMAP_PRESET_BINDINGS,
  type KeymapPresetId,
  createKeymapExtension,
} from "../features/onboarding-vsix.js";
import {
  DEFAULT_HILO_CM6_THEME,
  type DeclarativeVsixTheme,
  createThemeExtension,
} from "../theme/editor-theme.js";
import { createEditorState, documentExtensions, largeFileMode } from "./editor-state.js";
import { detectLanguageFromPath } from "./languages.js";

const documentSwitchAnnotation = Annotation.define<boolean>();
const transactionOriginAnnotation = Annotation.define<TransactionOrigin>();

export interface HiloEditorStoreSnapshot {
  readonly documentId: string;
  readonly sessionGeneration: number;
  readonly revision: number;
  readonly imeComposing: boolean;
  readonly lastAckSnapshot: EditorSnapshot | null;
  readonly droppedStaleIpcPackets: number;
  /** Diagnostics refused or dropped because the text had changed since they were computed. */
  readonly discardedStaleDiagnostics: number;
  /** Language server answers (completions, edits, locations) dropped for the same reason. */
  readonly discardedStaleLanguageAnswers: number;
  readonly mountCount: number;
  readonly activeKeymapPreset: KeymapPresetId;
  readonly activeThemeLabel: string;
  readonly loadedVsixCount: number;
  readonly lastIpcError: string | null;
}

/** One edit of an accepted Judge change, in UTF-16 offsets of the current text. */
export interface AcceptedChange {
  readonly from: number;
  readonly to: number;
  readonly insert: string;
}

export interface HiloEditorOptions {
  readonly initialDocumentId: string;
  readonly initialContent: string;
  readonly ipcChannel: BinaryIpcChannel;
  readonly initialDecorations?: readonly EditorRangeDecoration[];
  readonly initialKeymapPreset?: KeymapPresetId;
  readonly initialTheme?: DeclarativeVsixTheme;
}

/**
 * Imperatively mounted CodeMirror 6 Editor controller strictly isolated from React re-renders.
 * Never unmounts/remounts `EditorView` on state updates or tab switches (`mountCount === 1`).
 */
export class HiloEditorView {
  private view: EditorView | null = null;
  private documentId: string;
  private sessionGeneration = 1;
  private localRevision = 0;
  private opSequence = 0;
  private imeComposing = false;
  private imeBasePos: number | null = null;
  private imePreviewLength = 0;
  private pendingSaveWaiters: Array<() => void> = [];
  private lastAckSnapshot: EditorSnapshot | null = null;
  private lastIpcError: string | null = null;
  private latestIpcOperation: Promise<void> | void = undefined;
  private droppedStaleIpcPackets = 0;
  private discardedStaleDiagnostics = 0;
  private readonly revisionHistory = new RevisionHistory();
  private readonly languageFeatures = new LanguageFeatureClient({
    current: () => ({
      documentId: this.documentId,
      sessionGeneration: this.sessionGeneration,
      revision: this.localRevision,
    }),
    view: () => this.getEditorView(),
    discardStale: () => {
      this.discardedStaleLanguageAnswers += 1;
      this.notifyStoreListeners();
    },
  });
  private discardedStaleLanguageAnswers = 0;
  private readonly inlineCompletion = new InlineCompletionClient({
    current: () => ({
      documentId: this.documentId,
      sessionGeneration: this.sessionGeneration,
      revision: this.localRevision,
    }),
  });
  private readonly breakpointListeners = new Set<(lines: readonly number[]) => void>();
  private mountCount = 0;
  private activeKeymapPreset: KeymapPresetId;
  private customKeybindings: Cm6TranslatedKeybinding[] = [];
  private activeTheme: DeclarativeVsixTheme;
  private registeredSnippets: DeclarativeVsixSnippet[] = [];
  private loadedVsixBundles: DeclarativeVsixBundle[] = [];
  private lastTriggeredKeyCommand: string | null = null;
  private readonly keymapCompartment = new Compartment();
  private readonly themeCompartment = new Compartment();
  private readonly historyCompartment = new Compartment();
  /** Grammar + highlighting of the file shown; swapped in place when another file is opened. */
  private large = false;
  private readonly languageCompartment = new Compartment();
  private unsubscribeIpc: (() => void) | null = null;
  private readonly storeListeners = new Set<() => void>();
  private readonly ipcChannel: BinaryIpcChannel;

  constructor(options: HiloEditorOptions) {
    this.large = largeFileMode(options.initialContent);
    this.documentId = options.initialDocumentId;
    this.ipcChannel = options.ipcChannel;
    this.activeKeymapPreset = options.initialKeymapPreset ?? "VsCode";
    this.activeTheme = options.initialTheme ?? DEFAULT_HILO_CM6_THEME;
    this.trackIpcOperation(
      this.ipcChannel.openDocument(this.documentId, this.sessionGeneration, options.initialContent),
    );

    this.unsubscribeIpc = this.ipcChannel.onBinarySnapshot((payload) => {
      this.handleIncomingBinarySnapshot(payload);
    });

    const state = createEditorState(
      {
        large: this.large,
        historyCompartment: this.historyCompartment,
        languageCompartment: this.languageCompartment,
        keymapCompartment: this.keymapCompartment,
        themeCompartment: this.themeCompartment,
        activeKeymapPreset: this.activeKeymapPreset,
        customKeybindings: this.customKeybindings,
        activeTheme: this.activeTheme,
        languageFeatures: this.languageFeatures,
        inlineCompletion: this.inlineCompletion.extension(),
        hostDeltaSync: this.createHostDeltaSyncExtension(),
        onKeyCommand: this.onKeyCommand,
      },
      options.initialDocumentId,
      options.initialContent,
      options.initialDecorations ?? [],
    );
    this.view = new EditorView({ state });
  }

  /**
   * Mount the singleton `EditorView` into a DOM container once.
   * Subsequent calls with the same container are no-ops so React re-renders never remount CM6.
   */
  mount(container: HTMLElement): EditorView {
    if (!this.view) {
      throw new Error("HiloEditorView has been destroyed");
    }
    if (this.view.dom.parentElement !== container) {
      container.appendChild(this.view.dom);
      this.mountCount += 1;
      this.notifyStoreListeners();
    }
    return this.view;
  }

  getEditorView(): EditorView {
    if (!this.view) {
      throw new Error("HiloEditorView has been destroyed");
    }
    return this.view;
  }

  getDocumentText(): string {
    return this.getEditorView().state.doc.toString();
  }

  getDecorations(): readonly EditorRangeDecoration[] {
    return this.getEditorView().state.field(hiloStateField).ranges;
  }

  setValidationDecorations(decorations: readonly EditorRangeDecoration[]): void {
    const view = this.getEditorView();
    view.dispatch({
      effects: setHiloDecorationsEffect.of(decorations),
    });
  }

  /**
   * Shows the diagnostics one tool computed for one revision of this document (`LOT-010`).
   *
   * The batch replaces that tool's previous diagnostics. It is refused as a whole if it was
   * computed for another document, an earlier opening of this one, or a revision the editor
   * cannot map from. If the text has changed since `base_revision`, each diagnostic is either
   * shifted by the edits made around it or, when its line was edited, discarded: a diagnostic
   * is never drawn at offsets that no longer hold the code it was computed for.
   */
  applyDocumentDiagnostics(batch: DocumentDiagnostics): DiagnosticsApplyResult {
    const reject = (rejected: NonNullable<DiagnosticsApplyResult["rejected"]>) => {
      this.discardedStaleDiagnostics += batch.items.length;
      this.notifyStoreListeners();
      return { applied: 0, discarded: batch.items.length, rejected };
    };
    if (
      batch.document_id !== this.documentId ||
      batch.session_generation !== this.sessionGeneration
    ) {
      return reject("stale-session");
    }
    const rebased = this.revisionHistory.rebase(
      diagnosticsFromBatch(batch),
      batch.base_revision,
      this.localRevision,
    );
    if (!rebased) return reject("unknown-revision");
    this.discardedStaleDiagnostics += rebased.discarded;
    this.getEditorView().dispatch({
      effects: setSourceDiagnosticsEffect.of({ source: batch.source, diagnostics: rebased.kept }),
    });
    this.notifyStoreListeners();
    return { applied: rebased.kept.length, discarded: rebased.discarded };
  }

  /**
   * Connects the host's language servers: completions, F12 go to definition, Shift+Alt+F
   * formatting. `navigate` is called when a definition is in another file.
   */
  setLanguageFeatureProvider(
    provider: LanguageFeatureProvider | null,
    navigate?: NavigateToLocation,
  ): void {
    this.languageFeatures.setProvider(provider, navigate);
  }

  /** Connects the host's model gateway: ghost-text suggestions, Tab accepts (`LOT-014`). */
  setInlineCompletionProvider(provider: InlineCompletionProvider | null): void {
    this.inlineCompletion.setProvider(provider);
  }

  setInlineCompletionOptions(options: InlineCompletionOptions | null): void {
    this.inlineCompletion.setOptions(options);
  }

  getInlineCompletion(): InlineCompletionClient {
    return this.inlineCompletion;
  }

  /** Language features of the current revision; answers that arrive late are dropped. */
  getLanguageFeatures(): LanguageFeatureClient {
    return this.languageFeatures;
  }

  /** Breakpoints of the shown document (1-based lines), as moved by the edits since. */
  getBreakpointLines(): number[] {
    return breakpointLines(this.getEditorView().state);
  }

  /** Shows these breakpoints (another document's, after a switch). */
  setBreakpointLines(lines: readonly number[]): void {
    this.getEditorView().dispatch({ effects: setBreakpointsEffect.of(lines) });
  }

  /** Highlights where the debugged program is paused (1-based line), or clears it with null. */
  setExecutionLine(line: number | null): void {
    this.getEditorView().dispatch({ effects: setExecutionLineEffect.of(line) });
  }

  /** The paused line shown in this document, as moved by the edits since; null if none. */
  getExecutionLine(): number | null {
    return executionLineNumber(this.getEditorView().state);
  }

  /** Puts the cursor at the start of a 1-based line and scrolls it to the middle. */
  revealLine(line: number): void {
    const view = this.getEditorView();
    const doc = view.state.doc;
    const from = doc.line(Math.min(Math.max(1, line), doc.lines)).from;
    view.dispatch({
      selection: { anchor: from },
      effects: EditorView.scrollIntoView(from, { y: "center" }),
    });
  }

  /** Called with the lines whenever the user (or an edit) changes the breakpoints. */
  onBreakpointsChange(listener: (lines: readonly number[]) => void): () => void {
    this.breakpointListeners.add(listener);
    return () => this.breakpointListeners.delete(listener);
  }

  /** Diagnostics currently shown, at offsets of the current text. */
  getDiagnostics(): readonly EditorDiagnostic[] {
    return this.getEditorView().state.field(diagnosticsField).diagnostics;
  }

  /**
   * Switch to another file inside the existing `EditorView` instance without remounting DOM.
   * Increments `sessionGeneration` so any delayed IPC event from the previous file is dropped.
   */
  switchDocument(
    nextDocumentId: string,
    nextContent: string,
    decorations: readonly EditorRangeDecoration[] = [],
  ): void {
    const view = this.getEditorView();
    const large = largeFileMode(nextContent);
    const languageChanged =
      large !== this.large ||
      detectLanguageFromPath(nextDocumentId) !== detectLanguageFromPath(this.documentId);
    this.sessionGeneration += 1;
    this.large = large;
    this.documentId = nextDocumentId;
    this.localRevision = 0;
    this.revisionHistory.clear();
    this.imeComposing = false;
    this.imeBasePos = null;
    this.imePreviewLength = 0;
    this.lastAckSnapshot = null;

    this.trackIpcOperation(
      this.ipcChannel.openDocument(this.documentId, this.sessionGeneration, nextContent),
    );

    // Undo history belongs to one document: drop it with the old text, so Ctrl+Z in the next
    // file can never bring the previous file's content back (and get saved over it).
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: nextContent },
      selection: CmSelection.cursor(0),
      effects: [
        this.historyCompartment.reconfigure([]),
        ...(languageChanged
          ? [
              this.languageCompartment.reconfigure(
                documentExtensions(
                  nextDocumentId,
                  large,
                  this.languageFeatures,
                  this.inlineCompletion.extension(),
                ),
              ),
            ]
          : []),
        clearDiagnosticsEffect.of(null),
        // Breakpoints belong to the previous file (the cockpit restores this one's).
        setBreakpointsEffect.of([]),
        setHiloDecorationsEffect.of(decorations),
        suppressLocalInvalidationAnnotation.of(true),
      ],
      annotations: [documentSwitchAnnotation.of(true), Transaction.addToHistory.of(false)],
    });
    view.dispatch({ effects: this.historyCompartment.reconfigure(history()) });

    this.notifyStoreListeners();
  }

  /**
   * Dispatch a local user edit at UTF-16 offsets `[from, to)`.
   */
  dispatchUserEdit(
    from: number,
    to: number,
    insertedText: string,
    origin: TransactionOrigin = "User",
  ): void {
    const view = this.getEditorView();
    const nextCursor = from + insertedText.length;
    view.dispatch({
      changes: { from, to, insert: insertedText },
      selection: CmSelection.cursor(nextCursor),
      annotations: transactionOriginAnnotation.of(origin),
    });
  }

  /**
   * Applies a change the user accepted in a Judge review (`LOT-015`): `changes` are in the
   * coordinates of the current text and were planned by the Host on `baseRevision`. Nothing is
   * dispatched (and `false` returned) if another document is shown or the text moved since:
   * the Host would refuse the transaction anyway. The Host's states for the new ranges follow.
   */
  applyAcceptedChange(
    documentId: string,
    sessionGeneration: number,
    baseRevision: number,
    changes: readonly AcceptedChange[],
    taskId: string,
  ): boolean {
    if (
      documentId !== this.documentId ||
      sessionGeneration !== this.sessionGeneration ||
      baseRevision !== this.localRevision ||
      this.imeComposing
    ) {
      return false;
    }
    this.getEditorView().dispatch({
      changes: changes.map((change) => ({
        from: change.from,
        to: change.to,
        insert: change.insert,
      })),
      effects: suppressLocalInvalidationAnnotation.of(true),
      annotations: transactionOriginAnnotation.of({ Agent: { task_id: taskId } }),
    });
    return true;
  }

  /** Waits for the last document open or edit to reach the authoritative Host. */
  async waitForDocumentSync(): Promise<void> {
    await this.latestIpcOperation;
  }

  /**
   * Begin an IME composition session (`compositionstart`).
   * While active, snapshot freezes and disk saves are deferred until `endImeComposition`.
   */
  startImeComposition(atPos?: number): void {
    const view = this.getEditorView();
    this.imeComposing = true;
    this.imeBasePos = atPos ?? view.state.selection.main.head;
    this.imePreviewLength = 0;
    this.notifyStoreListeners();
  }

  /**
   * Update the pre-edit IME composition text in the editor buffer without allowing premature save.
   */
  updateImeComposition(preeditText: string): void {
    if (!this.imeComposing) {
      this.startImeComposition();
    }
    const view = this.getEditorView();
    const from = this.imeBasePos ?? view.state.selection.main.head;
    const to = from + this.imePreviewLength;
    this.imePreviewLength = preeditText.length;
    view.dispatch({
      changes: { from, to, insert: preeditText },
      selection: CmSelection.cursor(from + preeditText.length),
      annotations: transactionOriginAnnotation.of("User"),
    });
  }

  /**
   * Complete the IME composition session (`compositionend`), committing the final composed string
   * and unblocking any deferred save/snapshot requests.
   */
  endImeComposition(finalCommittedText?: string): void {
    const view = this.getEditorView();
    if (finalCommittedText !== undefined) {
      const from = this.imeBasePos ?? view.state.selection.main.head;
      const to = from + this.imePreviewLength;
      this.imeComposing = false;
      this.imeBasePos = null;
      this.imePreviewLength = 0;
      view.dispatch({
        changes: { from, to, insert: finalCommittedText },
        selection: CmSelection.cursor(from + finalCommittedText.length),
        annotations: transactionOriginAnnotation.of("User"),
      });
    } else {
      this.imeComposing = false;
      this.imeBasePos = null;
      this.imePreviewLength = 0;
    }

    const waiters = this.pendingSaveWaiters.splice(0, this.pendingSaveWaiters.length);
    for (const resume of waiters) {
      resume();
    }
    this.notifyStoreListeners();
  }

  /**
   * Request an atomic disk save for the currently active `(documentId, sessionGeneration)`.
   * If an IME composition is active, waits until `compositionend` before flushing to disk.
   */
  async requestSave(): Promise<EditorSnapshot> {
    if (this.imeComposing) {
      await new Promise<void>((resolve) => {
        this.pendingSaveWaiters.push(resolve);
      });
    }
    const targetDocId = this.documentId;
    const targetGen = this.sessionGeneration;
    const binarySnap = await this.ipcChannel.requestAtomicSave(targetDocId, targetGen);
    const decoded = decodeEditorSnapshotBinary(binarySnap);
    if (
      decoded.document_id === this.documentId &&
      decoded.session_generation === this.sessionGeneration
    ) {
      this.lastAckSnapshot = decoded;
      this.notifyStoreListeners();
    }
    return decoded;
  }

  getStoreSnapshot(): HiloEditorStoreSnapshot {
    return {
      documentId: this.documentId,
      sessionGeneration: this.sessionGeneration,
      revision: this.localRevision,
      imeComposing: this.imeComposing,
      lastAckSnapshot: this.lastAckSnapshot,
      droppedStaleIpcPackets: this.droppedStaleIpcPackets,
      discardedStaleDiagnostics: this.discardedStaleDiagnostics,
      discardedStaleLanguageAnswers: this.discardedStaleLanguageAnswers,
      mountCount: this.mountCount,
      activeKeymapPreset: this.activeKeymapPreset,
      activeThemeLabel: this.activeTheme.label,
      loadedVsixCount: this.loadedVsixBundles.length,
      lastIpcError: this.lastIpcError,
    };
  }

  /**
   * Switch active keymap preset (`VS Code`, `Vim`, `JetBrains`) in-place via CodeMirror 6 Compartment
   * without unmounting or remounting `EditorView` (`mountCount === 1`).
   */
  setKeymapPreset(
    preset: KeymapPresetId,
    customBindings?: readonly Cm6TranslatedKeybinding[],
  ): void {
    const view = this.getEditorView();
    this.activeKeymapPreset = preset;
    if (customBindings !== undefined) {
      this.customKeybindings = [...customBindings];
    }
    view.dispatch({
      effects: this.keymapCompartment.reconfigure(
        createKeymapExtension(this.activeKeymapPreset, this.customKeybindings, this.onKeyCommand),
      ),
    });
    this.notifyStoreListeners();
  }

  private readonly onKeyCommand = (command: string): boolean => {
    this.lastTriggeredKeyCommand = command;
    if (command === "jetbrains.reformatCode" || command === "editor.action.formatDocument") {
      return !this.large && this.languageFeatures.runFormat();
    }
    return false;
  };

  getKeymapPreset(): KeymapPresetId {
    return this.activeKeymapPreset;
  }

  getActiveKeybindings(): readonly Cm6TranslatedKeybinding[] {
    return [...KEYMAP_PRESET_BINDINGS[this.activeKeymapPreset], ...this.customKeybindings];
  }

  getLastTriggeredKeyCommand(): string | null {
    return this.lastTriggeredKeyCommand;
  }

  /**
   * Apply a declarative `.vsix` theme in-place via CodeMirror 6 Compartment.
   */
  setTheme(theme: DeclarativeVsixTheme): void {
    const view = this.getEditorView();
    this.activeTheme = theme;
    view.dispatch({
      effects: this.themeCompartment.reconfigure(createThemeExtension(theme)),
    });
    this.notifyStoreListeners();
  }

  getActiveTheme(): DeclarativeVsixTheme {
    return this.activeTheme;
  }

  /**
   * Load a Tier-1 declarative `.vsix` bundle (`LOT-006`) into CodeMirror 6:
   * registers its themes, snippets, and keybindings while executing `0` imperative JS entrypoints.
   */
  applyDeclarativeVsixBundle(bundle: DeclarativeVsixBundle): void {
    this.loadedVsixBundles.push(bundle);
    if (bundle.snippets.length > 0) {
      this.registeredSnippets.push(...bundle.snippets);
    }
    if (bundle.keybindings.length > 0) {
      this.customKeybindings.push(...bundle.keybindings);
      this.setKeymapPreset(this.activeKeymapPreset);
    }
    const firstTheme = bundle.themes[0];
    if (firstTheme) {
      this.setTheme(firstTheme);
    } else {
      this.notifyStoreListeners();
    }
  }

  getRegisteredSnippets(): readonly DeclarativeVsixSnippet[] {
    return this.registeredSnippets;
  }

  /**
   * Expand a registered `.vsix` snippet by its prefix at the current cursor position.
   */
  expandSnippetByPrefix(prefix: string): boolean {
    const snippet = this.registeredSnippets.find((s) => s.prefix === prefix);
    if (!snippet) {
      return false;
    }
    const view = this.getEditorView();
    const { from, to } = view.state.selection.main;
    const template = snippet.body.join("\n").replace(/(?<!\\)\$(\d+)/g, "$${$1}");
    insertSnippet(template)(view, { label: snippet.name }, from, to);
    return true;
  }

  /**
   * 1-click reset to Hilo default theme, `VS Code` keymap preset, and clean custom bindings/snippets.
   */
  resetToHiloDefaults(): void {
    this.customKeybindings = [];
    this.registeredSnippets = [];
    this.loadedVsixBundles = [];
    this.setKeymapPreset("VsCode", []);
    this.setTheme(DEFAULT_HILO_CM6_THEME);
  }

  subscribe(listener: () => void): () => void {
    this.storeListeners.add(listener);
    return () => {
      this.storeListeners.delete(listener);
    };
  }

  destroy(): void {
    if (this.unsubscribeIpc) {
      this.unsubscribeIpc();
      this.unsubscribeIpc = null;
    }
    if (this.view) {
      this.view.destroy();
      this.view = null;
    }
    this.storeListeners.clear();
  }

  private createHostDeltaSyncExtension() {
    return [
      EditorView.domEventHandlers({
        compositionstart: () => {
          this.imeComposing = true;
          this.notifyStoreListeners();
          return false;
        },
        compositionend: () => {
          this.imeComposing = false;
          const waiters = this.pendingSaveWaiters.splice(0, this.pendingSaveWaiters.length);
          for (const resume of waiters) {
            resume();
          }
          this.notifyStoreListeners();
          return false;
        },
      }),
      EditorView.updateListener.of((update) => {
        if (update.state.field(breakpointsField) !== update.startState.field(breakpointsField)) {
          const lines = breakpointLines(update.state);
          for (const listener of this.breakpointListeners) listener(lines);
        }
        if (!update.docChanged) {
          return;
        }
        const isSwitch = update.transactions.some((tr) => tr.annotation(documentSwitchAnnotation));
        if (isSwitch) {
          return;
        }

        // host-core applies a transaction's changes one after another, each on the text left by
        // the previous one; CM6 reports them all in pre-edit coordinates. Shift each change by
        // the length delta of the ones before it (they come in ascending, non-overlapping order).
        const changes: TextChange[] = [];
        let shift = 0;
        update.changes.iterChanges((fromA, toA, _fromB, _toB, inserted) => {
          const insertedText = inserted.toString();
          changes.push({
            range_utf16: { start: fromA + shift, end: toA + shift },
            range_utf8: null,
            inserted_text: insertedText,
          });
          shift += insertedText.length - (toA - fromA);
        });

        if (changes.length === 0) {
          return;
        }

        const origin =
          update.transactions
            .map((tr) => tr.annotation(transactionOriginAnnotation))
            .find((o): o is TransactionOrigin => o !== undefined) ?? "User";

        const sel = update.state.selection.main;
        const headLine = update.state.doc.lineAt(sel.head);
        const baseRevision = this.localRevision;
        // Kept so that diagnostics computed for this revision can still be placed, or refused,
        // if they arrive after the text has moved on.
        this.revisionHistory.record(baseRevision, update.startState.doc, update.changes.desc);
        this.localRevision += 1;
        this.opSequence += 1;

        const tx: EditorTransaction = {
          schema_version: CONTRACT_SCHEMA_VERSION,
          document_id: this.documentId,
          session_generation: this.sessionGeneration,
          base_revision: baseRevision,
          op_id: `op-${this.sessionGeneration}-${this.opSequence}`,
          changes,
          selection: {
            anchor: sel.anchor,
            head: sel.head,
            cursor_line_col: {
              line: headLine.number - 1,
              col_utf16: sel.head - headLine.from,
            },
          },
          origin,
          ime_composing: this.imeComposing || update.view.composing,
        };

        const binaryPayload = encodeEditorTransactionBinary(tx);
        this.trackIpcOperation(this.ipcChannel.sendBinaryTransaction(binaryPayload));
        this.notifyStoreListeners();
      }),
    ];
  }

  private handleIncomingBinarySnapshot(payload: Uint8Array): void {
    const snapshot = decodeEditorSnapshotBinary(payload);
    // Strict (document_id, session_generation) guard:
    // Drop any delayed IPC event belonging to a previous file or stale generation.
    if (
      snapshot.document_id !== this.documentId ||
      snapshot.session_generation !== this.sessionGeneration
    ) {
      this.droppedStaleIpcPackets += 1;
      this.notifyStoreListeners();
      return;
    }

    this.lastAckSnapshot = snapshot;
    this.lastIpcError = null;
    this.notifyStoreListeners();
  }

  private trackIpcOperation(operation: void | Promise<void>): void {
    this.latestIpcOperation = operation;
    if (!operation) return;
    void operation.catch((error: unknown) => {
      this.lastIpcError = error instanceof Error ? error.message : "Editor IPC operation failed";
      this.notifyStoreListeners();
    });
  }

  private notifyStoreListeners(): void {
    for (const listener of this.storeListeners) {
      listener();
    }
  }
}
