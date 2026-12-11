import type { HiloEditorView } from "@hilo/editor-cm6";
import type { FileChange } from "../../agent/changes-view.js";
import { diffView } from "../../agent/tool-card-view.js";
import { baseName } from "../../agent/tool-presentation.js";
import type { JudgeReviewPanel } from "../../judge/review-panel.js";
import { UiPreferences, browserStorage } from "../../state/ui-preferences.js";
import type { CockpitFileTreeNode, CockpitStoreBundle } from "../../stores/index.js";
import { fileTreeIconColor, fileTreeIconSvg } from "../../theme/file-tree-icons.js";
import { type ThinScrollbar, attachThinScrollbar } from "../../ui/thin-scrollbar.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import { askUnsavedChoice } from "../dialogs/unsaved-dialog.js";
import { type HeaderTabSpec, HeaderTabs } from "../panels/header-tabs.js";
import { TREE_SHOW_ICON } from "../panels/panel-icons.js";
import { FileTreePanel } from "./file-tree-panel.js";
import { NewInspectorTab } from "./new-tab.js";

const TOOL_TAB_PREFIX = "\u0000tool:";
const CHANGES_TAB = "\u0000changes";
const tabIcon = (paths: string, strokeWidth: number) =>
  `<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="${strokeWidth}" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${paths}</svg>`;

const CHANGES_ICON = tabIcon(
  '<rect x="4" y="4" width="16" height="16" rx="3"/><path d="M12 7v5m-2.5-2.5h5m-5 6h5"/>',
  1.2,
);
const FILES_ICON =
  '<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" stroke="currentColor" stroke-width="0.2" stroke-linejoin="round" d="M19.435 19.94H4.565a2.5 2.5 0 0 1-2.5-2.5V6.56a2.5 2.5 0 0 1 2.5-2.5h5.27a2.5 2.5 0 0 1 2.457 2.04l.042.222a.5.5 0 0 0 .491.408h6.61a2.5 2.5 0 0 1 2.5 2.5v8.21a2.5 2.5 0 0 1-2.5 2.5M4.565 5.06a1.5 1.5 0 0 0-1.5 1.5v10.88a1.5 1.5 0 0 0 1.5 1.5h14.87a1.5 1.5 0 0 0 1.5-1.5V9.23a1.5 1.5 0 0 0-1.5-1.5h-6.61a1.5 1.5 0 0 1-1.474-1.225l-.042-.221A1.5 1.5 0 0 0 9.835 5.06Z"/></svg>';
const TERMINAL_ICON = tabIcon(
  '<rect x="4" y="4" width="16" height="16" rx="3"/><path d="m8 9 2.5 2.5L8 14m5.5 0H16"/>',
  1.2,
);
const NEW_TAB_ICON = tabIcon('<path d="M12 4v16M4 12h16"/>', 1.5);
const ADD_TAB_ICON = tabIcon('<path d="M12 5v14M5 12h14"/>', 1.5);

export interface InspectorOptions {
  readonly stores: CockpitStoreBundle;
  readonly preferences?: UiPreferences;
  readonly editorView: HiloEditorView;
  readonly header: HTMLElement;
  readonly startWithEmptyInspector?: boolean;
  readonly openTerminal?: () => void;
  readonly readWorkspaceFile?: (path: string) => Promise<string>;
  /** Asks the user for a project folder; shown in the file tree while no project is open. */
  readonly openWorkspace?: () => Promise<readonly CockpitFileTreeNode[] | null>;
  /** Saves the document currently shown in the editor. */
  readonly saveActiveDocument: () => Promise<void>;
  /** Re-runs native analysis once a file is shown. */
  readonly onFileShown: (path: string) => void;
  readonly onTreeScroll: (scrollTopPx: number, viewportHeightPx: number) => void;
  /** Called when files stop or start having unsaved changes without an edit (discard, project switch). */
  readonly onUnsavedChange?: () => void;
}

/**
 * Zone 4: the code editor with its open-file tabs, and the project file tree beside it.
 * The CodeMirror 6 view is mounted once and only ever hidden, never unmounted.
 * Open tabs belong to a work group (a Zone 3 tab); each project and group remembers its own.
 */

export class Inspector {
  readonly element: HTMLElement;
  readonly editorHost: HTMLElement;
  readonly tree: FileTreePanel;
  private readonly previewHost: HTMLElement;
  /** A Judge review shown in place of the editor (`LOT-015`). */
  private readonly reviewViewport: HTMLElement;
  private readonly reviewScrollbar: ThinScrollbar;
  private readonly reviewHost: HTMLElement;
  /** Judge progress and "ready for review" notices, above the editor. */
  readonly judgeBanner: HTMLElement;
  private review: JudgeReviewPanel | null = null;
  private readonly changesTree: FileTreePanel;
  private readonly emptyChanges: HTMLElement;
  private reviewActive = false;
  private turnReview: HTMLElement | null = null;
  private readonly empty: HTMLElement;
  private readonly tabs: HeaderTabs;
  private readonly addTab: HTMLButtonElement;
  private canAddTabs = false;
  private readonly launcher: NewInspectorTab;
  private readonly filesEmpty: HTMLElement;
  private newTabSequence = 0;
  private toolTab: string | null = null;
  private filesTabs = new Map<string, string | null>();
  private filesDocument: string | null = null;
  private lastFile: string | null = null;
  private editorScrollbar: ThinScrollbar | null = null;
  /**
   * The file tree can be hidden: the editor then takes the whole panel and the tree slides in
   * over it while the pointer is on its edge, with a button to keep it visible again.
   */
  private readonly preferences: UiPreferences;
  private readonly unsubscribePreferences: () => void;
  private readonly body: HTMLElement;
  private readonly treeEdge: HTMLButtonElement;
  /** The header order. Choosing a view in a launcher uses that launcher’s position. */
  private tabOrder: string[] = [];
  /** Set when no file is shown; cleared as soon as another file is opened. */
  private closedDocId: string | null = null;
  private projectPath: string;
  private groupId: string;
  /** Open tabs and the shown file of every project/group that is not the active one. */
  private readonly tabsByScope = new Map<
    string,
    {
      tabs: string[];
      active: string | null;
      changesActive: boolean;
      canAddTabs: boolean;
      toolTab: string | null;
      filesTabs: Map<string, string | null>;
      filesDocument: string | null;
      lastFile: string | null;
    }
  >();
  /**
   * Unsaved edits of the projects that are not active, by project. Buffers are keyed by relative
   * path, so another project's file of the same name would overwrite them. Groups of the same
   * project share their buffers (it is the same file), so nothing is stashed between them.
   */
  private readonly unsavedByProject = new Map<string, Map<string, string>>();
  /** Files shown in the current project, whose in-memory buffer can be trusted. */
  private loadedPaths = new Set<string>();
  /** Bumped by every open and scope change: a disk read that finishes late is dropped. */
  private openRequest = 0;

  constructor(
    doc: Document,
    private readonly options: InspectorOptions,
  ) {
    const { stores } = options;
    const navigation = stores.navigation.getState();
    this.projectPath = navigation.projectPath;
    this.groupId = navigation.activeGroupId;
    if (options.startWithEmptyInspector) {
      // Keep the restored buffer available without publishing a tab until the user opens a file.
      this.closedDocId = stores.zone4.getState().activeDocumentId;
      this.loadedPaths.add(this.closedDocId);
    }

    this.element = doc.createElement("section");
    this.element.className =
      "hilo-zone-4-inspector bg-main border border-divider rounded-tr-[16px] rounded-br-[16px] flex flex-col h-full overflow-hidden";
    this.element.setAttribute("aria-label", UI_STRINGS.shell.inspector);
    this.element.style.minWidth = "0";
    this.element.style.overflow = "hidden";
    this.element.style.position = "relative";

    this.previewHost = doc.createElement("div");
    this.previewHost.className =
      "hilo-zone-4-preview-host flex-1 w-full h-full overflow-auto p-0 bg-main select-text";
    this.editorHost = doc.createElement("div");
    this.editorHost.className =
      "hilo-zone-4-editor-host flex-1 w-full h-full overflow-hidden p-0 bg-main select-text";
    this.editorHost.dataset.isolatedCm6Container = "true";
    this.empty = doc.createElement("p");
    this.empty.className = "hilo-zone-4-empty";
    this.empty.textContent = UI_STRINGS.editor.noFile;
    this.empty.hidden = true;
    this.filesEmpty = doc.createElement("div");
    this.filesEmpty.className = "hilo-zone-4-files-empty";
    const emptyTitle = doc.createElement("strong");
    emptyTitle.textContent = UI_STRINGS.editor.openFile;
    const emptyHint = doc.createElement("span");
    emptyHint.textContent = UI_STRINGS.editor.selectFile;
    this.filesEmpty.append(emptyTitle, emptyHint);
    this.filesEmpty.hidden = true;

    this.launcher = new NewInspectorTab(doc, [
      {
        label: UI_STRINGS.editor.changesTab,
        icon: CHANGES_ICON,
        run: () => {
          const launcher = this.toolTab;
          const index = launcher ? this.tabOrder.indexOf(launcher) : -1;
          if (index >= 0) {
            // Keep an existing Changes tab where it is. Otherwise, use the launcher's slot.
            if (this.tabOrder.includes(CHANGES_TAB)) this.tabOrder.splice(index, 1);
            else this.tabOrder[index] = CHANGES_TAB;
          }
          this.openChanges();
        },
      },
      {
        label: UI_STRINGS.editor.filesTab,
        icon: FILES_ICON,
        run: () => {
          const key = this.toolTab;
          if (!key || !this.isLauncherTab(key)) return;
          this.filesTabs.set(key, null);
          this.selectFiles(key);
          this.tree.focusFilter();
        },
      },
      {
        label: UI_STRINGS.terminal.title,
        icon: TERMINAL_ICON,
        run: options.openTerminal
          ? () => {
              this.setCanAddTabs(true);
              options.openTerminal?.();
            }
          : undefined,
      },
    ]);

    this.reviewHost = doc.createElement("div");
    this.reviewHost.className = "hilo-zone-4-review-host";
    this.reviewHost.hidden = true;
    this.emptyChanges = doc.createElement("p");
    this.emptyChanges.className = "hilo-zone-4-changes-empty";
    this.emptyChanges.textContent = UI_STRINGS.editor.noChanges;
    this.emptyChanges.hidden = true;
    this.reviewViewport = doc.createElement("div");
    this.reviewViewport.className = "hilo-zone-4-review-viewport";
    this.reviewViewport.hidden = true;
    this.reviewViewport.append(this.reviewHost);
    this.reviewScrollbar = attachThinScrollbar(this.reviewViewport, this.reviewHost, "y", {
      followContent: true,
    });
    this.judgeBanner = doc.createElement("div");
    this.judgeBanner.className = "hilo-judge-banner";
    this.judgeBanner.setAttribute("role", "status");
    this.judgeBanner.hidden = true;

    const editorColumn = doc.createElement("div");
    editorColumn.className = "hilo-zone-4-editor-column";
    editorColumn.append(
      this.judgeBanner,
      this.previewHost,
      this.editorHost,
      this.reviewViewport,
      this.emptyChanges,
      this.empty,
      this.filesEmpty,
      this.launcher.element,
    );

    this.tree = new FileTreePanel(doc, {
      className: "hilo-zone-4-tree-column",
      withFilter: true,
      ...(options.openWorkspace
        ? {
            emptyAction: {
              label: UI_STRINGS.files.openFolder,
              run: async () => {
                const tree = await options.openWorkspace?.();
                if (tree) stores.setFileTree(tree);
              },
            },
          }
        : {}),
      onOpenFile: (node) => {
        void this.loadFile(
          node.path,
          (message) => this.tree.reportError(message),
          this.activeFilesTab(),
        );
      },
      onScroll: options.onTreeScroll,
      headerAction: { run: () => this.toggleTree() },
    });
    this.changesTree = new FileTreePanel(doc, {
      className: "hilo-zone-4-tree-column hilo-zone-4-changes-tree",
      label: UI_STRINGS.editor.changedFiles,
      filterLabel: UI_STRINGS.editor.filterChangedFiles,
      withFilter: true,
      onOpenFile: (node) => {
        this.review?.selectFile(node.path);
      },
    });
    this.changesTree.element.hidden = true;
    if (this.tree.actionButton) this.tree.actionButton.innerHTML = TREE_SHOW_ICON;

    // The edge strip that brings a hidden tree back: hovering it slides the tree in, clicking
    // it keeps the tree visible.
    this.treeEdge = doc.createElement("button");
    this.treeEdge.type = "button";
    this.treeEdge.className = "hilo-zone-4-tree-edge";
    this.treeEdge.innerHTML = TREE_SHOW_ICON;
    this.treeEdge.setAttribute("aria-label", UI_STRINGS.files.showTree);
    this.treeEdge.title = UI_STRINGS.files.showTree;
    this.treeEdge.addEventListener("click", () => this.setTreeHidden(false));

    this.body = doc.createElement("div");
    this.body.className = "hilo-zone-4-body";
    this.body.append(editorColumn, this.treeEdge, this.tree.element, this.changesTree.element);
    this.element.append(this.body);
    this.preferences = options.preferences ?? new UiPreferences(browserStorage(doc));
    this.unsubscribePreferences = this.preferences.subscribeSelector(
      (state) => state.treeHidden,
      () => this.applyTreeHidden(),
    );
    this.applyTreeHidden();

    const addTab = doc.createElement("button");
    this.addTab = addTab;
    addTab.hidden = true;
    addTab.disabled = true;
    addTab.type = "button";
    addTab.className = "hilo-header-tab-add";
    addTab.innerHTML = ADD_TAB_ICON;
    addTab.setAttribute("aria-label", UI_STRINGS.editor.newTab);
    addTab.title = UI_STRINGS.editor.newTab;
    addTab.addEventListener("click", () => this.openNewTab());
    this.tabs = new HeaderTabs(doc, options.header, {
      ariaLabel: UI_STRINGS.editor.openTabs,
      dataKey: "path",
      closeLabel: uiText.closeTab,
      unsavedLabel: UI_STRINGS.editor.unsaved,
      trailing: [addTab],
      onSelect: (key) => this.selectTab(key),
      onClose: (key) => {
        if (this.isDocumentTab(key)) this.requestCloseTab(key);
        else this.closeTab(key);
      },
    });
  }

  isTreeHidden(): boolean {
    return this.preferences.getState().treeHidden;
  }

  toggleTree(): void {
    this.setTreeHidden(!this.isTreeHidden());
  }

  setTreeHidden(hidden: boolean): void {
    this.preferences.setTreeHidden(hidden);
  }

  private applyTreeHidden(): void {
    const treeHidden = !this.reviewActive && !this.isLaunching() && this.isTreeHidden();
    this.body.dataset.treeHidden = String(treeHidden);
    const action = this.tree.actionButton;
    if (action) {
      action.hidden = this.isShowingReview();
      const label = treeHidden ? UI_STRINGS.files.pinTree : UI_STRINGS.files.hideTree;
      action.setAttribute("aria-label", label);
      action.title = label;
    }
    this.treeEdge.hidden = !treeHidden;
  }

  /** Mounts the singleton CodeMirror 6 view into its permanent container. */
  mountEditor(): void {
    this.options.editorView.mount(this.editorHost);
    this.editorScrollbar = attachThinScrollbar(
      this.editorHost,
      this.options.editorView.getEditorView().scrollDOM,
      "y",
    );
  }

  setOpen(open: boolean): void {
    // Collapsed (not unmounted): the CodeMirror 6 view must survive hiding the inspector.
    this.element.style.visibility = open ? "visible" : "hidden";
    this.element.toggleAttribute("inert", !open);
  }

  /** Syncs tabs and visibility with Zone 4 state. */
  update(): void {
    const z4 = this.options.stores.zone4.getState();
    if (z4.activeDocumentId !== this.closedDocId) {
      this.setCanAddTabs(true);
      if (this.filesDocument && this.filesDocument !== z4.activeDocumentId) {
        this.filesDocument = null;
      }
      this.closedDocId = null;
      this.loadedPaths.add(z4.activeDocumentId);
      if (!this.filesDocument) {
        this.lastFile = z4.activeDocumentId;
        this.ensureTab(z4.activeDocumentId);
      }
    }
    const noFile = this.closedDocId !== null;
    const launching = this.isLaunching();
    const filesTab = this.activeFilesTab();
    const filesPath = filesTab ? this.filesTabs.get(filesTab) : null;
    const filesEmpty = !!filesTab && (noFile || !filesPath || this.filesDocument !== filesPath);
    // With no file shown (empty group, last tab closed) nothing of the previous file may linger.
    this.element.dataset.syncedChatId = z4.syncedChatId;
    this.element.dataset.activeDocumentId =
      noFile || launching || filesEmpty ? "" : z4.activeDocumentId;
    this.element.dataset.activeInspectorTab = z4.activeInspectorTab;
    this.element.dataset.unsavedChanges = String(!noFile && z4.hasUnsavedChanges);
    this.element.dataset.recoveredFromWal = String(z4.recoveredFromWal);
    const pending = this.review?.fileChanges.size ?? 0;
    this.body.dataset.changesEmpty = String(
      this.reviewActive && (pending === 0 || !!this.turnReview),
    );
    this.body.dataset.launcherOpen = String(launching);
    this.tree.element.hidden = this.reviewActive || launching;
    this.launcher.element.hidden = !launching;
    this.filesEmpty.hidden = !filesEmpty;
    this.changesTree.element.hidden = !this.reviewActive || pending === 0 || !!this.turnReview;
    this.renderTabs(noFile ? null : z4.activeDocumentId);
    this.applyTreeHidden();

    const wasHidden = this.editorHost.style.display === "none";
    this.previewHost.style.display = "none";
    // The review is its own view: the editor is hidden (never unmounted) while it is shown.
    const reviewing = this.isShowingReview();
    const showEditor =
      !noFile && !reviewing && !launching && !filesEmpty && (!this.filesDocument || !!filesTab);
    this.editorHost.style.display = showEditor ? "block" : "none";
    if (this.review) this.review.element.hidden = !!this.turnReview;
    this.reviewHost.hidden = !reviewing || (pending === 0 && !this.turnReview);
    this.reviewViewport.hidden = this.reviewHost.hidden;
    this.emptyChanges.hidden = !reviewing || pending > 0 || !!this.turnReview;
    this.empty.hidden = !noFile || reviewing || !!this.toolTab;
    if (showEditor && wasHidden) {
      this.options.editorView.getEditorView().requestMeasure();
    }
    this.updateTree();
  }

  /** Opens the launcher, reusing an existing tab when the panel toggle brings it back. */
  openNewTab(reuse = false): void {
    const existing = reuse
      ? this.isLaunching()
        ? this.toolTab
        : this.tabOrder.filter((key) => this.isLauncherTab(key)).at(-1)
      : null;
    if (existing) {
      this.selectLauncher(existing);
      return;
    }
    const key = `${TOOL_TAB_PREFIX}${++this.newTabSequence}`;
    this.tabOrder.push(key);
    this.selectLauncher(key);
  }

  private isDocumentTab(key: string): boolean {
    return key !== CHANGES_TAB && !key.startsWith(TOOL_TAB_PREFIX);
  }

  private lastDocumentTab(): string | null {
    return this.tabOrder.filter((key) => this.isDocumentTab(key)).at(-1) ?? null;
  }

  private isLauncherTab(key: string): boolean {
    return key.startsWith(TOOL_TAB_PREFIX) && !this.filesTabs.has(key);
  }

  private isLaunching(): boolean {
    return this.toolTab !== null && this.isLauncherTab(this.toolTab);
  }

  private activeFilesTab(): string | null {
    return this.toolTab !== null && this.filesTabs.has(this.toolTab) ? this.toolTab : null;
  }

  private ensureTab(key: string): void {
    if (!this.tabOrder.includes(key)) this.tabOrder.push(key);
  }

  private selectTab(key: string): void {
    if (key === CHANGES_TAB) this.openChanges();
    else if (this.filesTabs.has(key)) this.selectFiles(key);
    else if (this.isLauncherTab(key)) this.selectLauncher(key);
    else void this.revealFile(key);
  }

  private selectLauncher(key: string): void {
    this.openRequest += 1;
    this.clearTurnReview();
    this.reviewActive = false;
    this.toolTab = key;
    this.update();
    this.launcher.focus();
  }

  private selectFiles(key: string): void {
    this.setCanAddTabs(true);
    this.openRequest += 1;
    this.clearTurnReview();
    this.reviewActive = false;
    this.toolTab = key;
    this.setTreeHidden(false);
    this.update();
    this.showFilesDocument(key);
  }

  private showFilesDocument(key: string): void {
    const path = this.filesTabs.get(key);
    if (!path) {
      this.openRandomFile(key);
    } else if (this.closedDocId !== null || this.filesDocument !== path) {
      void this.loadFile(path, (message) => this.tree.reportError(message), key);
    }
  }

  private openRandomFile(key: string): void {
    const candidates = this.options.stores.zone2
      .getState()
      .fileTree.filter((node) => !node.isDirectory);
    const tryNext = (error?: string) => {
      const index = Math.floor(Math.random() * candidates.length);
      const candidate = candidates[index];
      if (!candidate) {
        if (error) this.tree.reportError(error);
        return;
      }

      // Try other files if the host cannot read the selected one (for example, a binary).
      const last = candidates.pop();
      if (last && index < candidates.length) candidates[index] = last;
      void this.loadFile(candidate.path, tryNext, key);
    };
    tryNext();
  }

  private restoreEditor(): void {
    this.openRequest += 1;
    this.toolTab = null;
    if (this.filesDocument || this.closedDocId !== null) {
      const path = this.lastFile ?? this.lastDocumentTab();
      if (path) {
        void this.openFile(path);
        return;
      }
      this.closedDocId = this.options.stores.zone4.getState().activeDocumentId;
    }
    this.update();
  }

  /** Registers pending changes and optionally navigates to them. */
  showReview(content: HTMLElement, panel: JudgeReviewPanel, activate: boolean): void {
    if (content.parentElement !== this.reviewHost) {
      this.review?.element.remove();
      this.reviewHost.prepend(content);
    }
    this.review = panel;
    if (activate) {
      this.openChanges();
      return;
    }
    this.update();
  }

  /** Shows the recorded turn diff when there is no corresponding pending Judge proposal. */
  showTurnReview(changes: readonly FileChange[], chatTitle?: string): void {
    this.clearTurnReview();
    const doc = this.element.ownerDocument;
    const content = doc.createElement("div");
    content.className = "hilo-zone-4-turn-review";
    for (const { path, preview } of changes) {
      const section = doc.createElement("section");
      const heading = doc.createElement("h3");
      heading.textContent = chatTitle ? `${baseName(path)} · ${chatTitle}` : baseName(path);
      heading.title = path;
      section.append(heading);
      if (preview) section.append(diffView(doc, preview.lines, path, preview, true));
      content.append(section);
    }
    this.turnReview = content;
    this.reviewHost.append(content);
    this.openChanges(true);
    this.reviewHost.scrollTop = 0;
  }

  private clearTurnReview(): void {
    this.turnReview?.remove();
    this.turnReview = null;
  }

  private openChanges(keepTurnReview = false): void {
    this.setCanAddTabs(true);
    this.openRequest += 1;
    this.toolTab = null;
    if (!keepTurnReview) this.clearTurnReview();
    this.ensureTab(CHANGES_TAB);
    this.reviewActive = true;
    this.options.stores.toggleInspector(true);
    this.update();
  }

  /** Opens a file in the editor and switches to its tab. */
  revealFile(path: string, onError?: (message: string) => void): Promise<boolean> {
    if (this.reviewActive) {
      this.clearTurnReview();
      this.reviewActive = false;
    }
    this.toolTab = null;
    this.update();
    return this.openFile(path, onError);
  }

  dismissReview(): void {
    if (!this.reviewActive) return;
    this.clearTurnReview();
    this.reviewActive = false;
    this.restoreEditor();
  }

  /** Clears a review that is finished or belongs to the previous project. */
  closeReview(): void {
    if (!this.review) return;
    this.review.element.remove();
    this.review = null;
    this.update();
  }

  isShowingReview(): boolean {
    return this.reviewActive;
  }

  updateTree(): void {
    const { stores } = this.options;
    if (this.reviewActive) {
      const review = this.review;
      const nodes = review
        ? [...review.fileChanges.keys()].map(
            (path): CockpitFileTreeNode => ({
              path,
              name: path.split("/").pop() || path,
              depth: 0,
              isDirectory: false,
              validationState: "UnchangedBlue",
            }),
          )
        : [];
      this.changesTree.update(nodes, review?.selectedPath ?? "", review?.fileChanges);
      return;
    }
    const filesTab = this.activeFilesTab();
    const active =
      this.closedDocId === null &&
      (!filesTab || this.filesTabs.get(filesTab) === this.filesDocument)
        ? stores.zone4.getState().activeDocumentId
        : "";
    this.tree.update(stores.zone2.getState().fileTree, active);
  }

  /** Called after every edit/save: refreshes the unsaved dot of the tabs. */
  setUnsaved(hasUnsavedChanges: boolean): void {
    this.element.dataset.unsavedChanges = String(hasUnsavedChanges && this.closedDocId === null);
    this.renderTabs(
      this.closedDocId !== null ? null : this.options.stores.zone4.getState().activeDocumentId,
    );
  }

  /** Whether a file is shown in the editor (false for an empty group or after the last tab). */
  isShowingFile(): boolean {
    return this.closedDocId === null;
  }

  reportError(message: string): void {
    this.options.header.title = message;
  }

  private scopeKey(projectPath = this.projectPath, groupId = this.groupId): string {
    return `${projectPath}\u0000${groupId}`;
  }

  /**
   * Swaps the open tabs when the active project or work group changes. A project change also
   * resets the tree view and keeps the leaving project's unsaved edits aside.
   */
  changeScope(projectPath: string, groupId: string): void {
    if (projectPath === this.projectPath && groupId === this.groupId) return;
    const { stores } = this.options;
    const activeId = stores.zone4.getState().activeDocumentId;
    this.tabsByScope.set(this.scopeKey(), {
      tabs: this.tabOrder,
      active: this.closedDocId === null ? activeId : null,
      changesActive: this.reviewActive,
      canAddTabs: this.canAddTabs,
      toolTab: this.toolTab,
      filesTabs: this.filesTabs,
      filesDocument: this.filesDocument,
      lastFile: this.lastFile,
    });

    const projectChanged = projectPath !== this.projectPath;
    if (projectChanged) {
      const unsaved = new Map<string, string>();
      for (const path of stores.getUnsavedDocumentIds()) {
        const content = stores.getDocumentContent(path);
        if (this.loadedPaths.has(path) && content !== undefined) unsaved.set(path, content);
      }
      this.unsavedByProject.set(this.projectPath, unsaved);
    }

    this.clearTurnReview();
    this.projectPath = projectPath;
    this.groupId = groupId;
    this.openRequest += 1;
    const saved = this.tabsByScope.get(this.scopeKey());
    this.tabOrder = saved?.tabs ?? [];
    this.reviewActive = saved?.changesActive ?? false;
    this.setCanAddTabs(saved?.canAddTabs ?? false);
    this.toolTab = saved?.toolTab ?? null;
    this.filesTabs = saved?.filesTabs ?? new Map();
    this.filesDocument = saved?.filesDocument ?? null;
    this.lastFile = saved?.lastFile ?? null;
    if (projectChanged) {
      this.changesTree.reset();
      if (this.review) {
        this.reviewHost.replaceChildren();
        this.review = null;
        this.applyTreeHidden();
      }
      this.loadedPaths = new Set();
      // Put back the edits this project had when it was left, so returning never reloads from disk.
      for (const [path, content] of this.unsavedByProject.get(projectPath) ?? []) {
        stores.updateInMemoryDocumentContent(path, content, true);
        this.loadedPaths.add(path);
      }
      // They are in the buffers again: keeping the stash would count them twice, and go stale
      // once they are saved.
      this.unsavedByProject.delete(projectPath);
      this.tree.reset();
    }
    // The editor still holds the previous file: show the empty state until a file of this group is
    // shown (the one it had open is restored below).
    this.closedDocId = activeId;
    this.update();
    const filesTab = this.activeFilesTab();
    if (filesTab) {
      this.showFilesDocument(filesTab);
    } else if (saved?.active) {
      void this.loadFile(
        saved.active,
        (message) => this.reportError(message),
        null,
        saved.filesDocument === saved.active,
      );
    }
    this.options.onUnsavedChange?.();
  }

  /** Files with unsaved changes in projects that are not the open one (kept aside meanwhile). */
  stashedUnsavedCount(): number {
    let count = 0;
    for (const unsaved of this.unsavedByProject.values()) count += unsaved.size;
    return count;
  }

  /**
   * Saves every file of the open project that has unsaved changes, one after another (each is
   * shown in the editor, the only place that can save it). A file whose buffer is not known to
   * be current is skipped rather than read from disk over its edits.
   */
  async saveAllUnsaved(): Promise<void> {
    for (const path of this.options.stores.getUnsavedDocumentIds()) {
      if (!this.loadedPaths.has(path)) continue;
      if (!(await this.openFile(path))) continue;
      await this.options.saveActiveDocument();
    }
  }

  /**
   * Shows a file and keeps it as a tab. A file already shown in this project keeps its
   * in-memory content (including unsaved edits); otherwise it is read from disk first.
   * Resolves to whether the file ended up shown: a read that fails, or that a later open or a
   * project/group change overtook, shows nothing.
   */
  openFile(
    path: string,
    onError: (message: string) => void = (m) => this.reportError(m),
  ): Promise<boolean> {
    if (this.toolTab) {
      this.toolTab = null;
      this.update();
    }
    return this.loadFile(path, onError, null);
  }

  private loadFile(
    path: string,
    onError: (message: string) => void,
    filesTab: string | null,
    isFilesDocument = filesTab !== null,
  ): Promise<boolean> {
    const { stores, readWorkspaceFile } = this.options;
    this.openRequest += 1;
    const request = this.openRequest;
    const show = (content?: string) => {
      this.closedDocId = null;
      this.loadedPaths.add(path);
      this.filesDocument = isFilesDocument ? path : null;
      if (filesTab) this.filesTabs.set(filesTab, path);
      if (!isFilesDocument) this.ensureTab(path);
      stores.selectFileFromTree(path, content);
      this.update();
      this.options.onFileShown(path);
    };
    // Buffers are keyed by relative path, so another project's file of the same name must not
    // be mistaken for this one: only reuse a buffer already shown in the current project.
    const trusted = this.loadedPaths.has(path) && stores.getDocumentContent(path) !== undefined;
    if (trusted || !readWorkspaceFile) {
      show();
      return Promise.resolve(true);
    }
    return readWorkspaceFile(path).then(
      (content) => {
        if (request !== this.openRequest) return false;
        show(content);
        return true;
      },
      (error: unknown) => {
        if (request === this.openRequest) {
          onError(error instanceof Error ? error.message : UI_STRINGS.files.readFailed);
        }
        return false;
      },
    );
  }

  destroy(): void {
    this.openRequest += 1;
    this.unsubscribePreferences();
    this.tabs.destroy();
    this.tree.destroy();
    this.changesTree.destroy();
    this.editorScrollbar?.destroy();
    this.reviewScrollbar.destroy();
  }

  private renderTabs(activePath: string | null): void {
    const { stores } = this.options;
    const pending = this.review?.fileChanges.size ?? 0;
    this.tabs.update(
      this.tabOrder.map((key): HeaderTabSpec => {
        if (key === CHANGES_TAB) {
          return {
            key,
            label: pending
              ? `${UI_STRINGS.editor.changesTab} ${pending}`
              : UI_STRINGS.editor.changesTab,
            title: uiText.changesTabTitle(pending),
            icon: { svg: CHANGES_ICON },
            selected: this.reviewActive,
            data: { reviewTab: "true" },
          };
        }
        if (this.isLauncherTab(key)) {
          return {
            key,
            label: UI_STRINGS.editor.newTab,
            icon: { svg: NEW_TAB_ICON },
            selected: this.toolTab === key,
          };
        }
        const files = this.filesTabs.has(key);
        const path = files ? this.filesTabs.get(key) : key;
        const name = path?.split("/").pop() || UI_STRINGS.editor.filesTab;
        return {
          key,
          label: name,
          title: path ?? UI_STRINGS.editor.filesTab,
          icon: path
            ? { svg: fileTreeIconSvg(name), className: fileTreeIconColor(name) }
            : { svg: FILES_ICON },
          selected: files
            ? this.toolTab === key
            : !this.reviewActive && !this.toolTab && !this.filesDocument && key === activePath,
          unsaved: !!path && stores.isDocumentUnsaved(path),
          ...(files ? { data: { filesTab: "true" } } : {}),
        };
      }),
    );
  }

  /** Closes a tab; one with unsaved changes first asks whether to save, discard or keep it. */
  private requestCloseTab(path: string): void {
    const { stores } = this.options;
    if ([...this.filesTabs.values()].includes(path) || !stores.isDocumentUnsaved(path)) {
      this.closeTab(path);
      return;
    }
    const name = path.split("/").pop() || path;
    const tabs = this.tabOrder;
    void askUnsavedChoice(this.element, name).then(async (choice) => {
      if (choice === "cancel" || tabs !== this.tabOrder || !tabs.includes(path)) return;
      if (choice === "save") {
        try {
          // Only the shown document can be saved: bring the tab forward, and wait until it is.
          if (stores.zone4.getState().activeDocumentId !== path || this.closedDocId !== null) {
            if (!(await this.openFile(path))) return;
          }
          await this.options.saveActiveDocument();
        } catch (error: unknown) {
          this.reportError(error instanceof Error ? error.message : UI_STRINGS.editor.saveFailed);
          return; // keep the tab open: nothing is lost
        }
      } else {
        stores.discardDocumentBuffer(path);
        this.loadedPaths.delete(path);
        this.options.onUnsavedChange?.();
      }
      if (tabs === this.tabOrder) this.closeTab(path);
    });
  }

  private closeTab(key: string): void {
    const index = this.tabOrder.indexOf(key);
    if (index < 0) return;
    const activeId = this.options.stores.zone4.getState().activeDocumentId;
    const currentDocument = key === activeId && this.closedDocId === null && !this.filesDocument;
    const wasSelected = this.reviewActive
      ? key === CHANGES_TAB
      : this.toolTab
        ? key === this.toolTab
        : currentDocument;
    this.tabOrder.splice(index, 1);
    this.filesTabs.delete(key);
    if (key === CHANGES_TAB) this.clearTurnReview();
    if (currentDocument) this.closedDocId = activeId;
    if (this.lastFile === key) {
      this.lastFile = this.lastDocumentTab();
    }

    if (wasSelected) {
      this.openRequest += 1;
      this.toolTab = null;
      this.reviewActive = false;
      const next = this.tabOrder[index] ?? this.tabOrder[index - 1];
      if (next) {
        this.selectTab(next);
        return;
      }
    }
    if (this.tabOrder.length === 0) this.closedDocId = activeId;
    this.update();
    this.collapseIfNoTabs();
  }

  private setCanAddTabs(enabled: boolean): void {
    if (this.canAddTabs === enabled) return;
    this.canAddTabs = enabled;
    this.addTab.hidden = !enabled;
    this.addTab.disabled = !enabled;
  }

  private collapseIfNoTabs(): void {
    if (this.tabOrder.length) return;
    this.openRequest += 1;
    this.setCanAddTabs(false);
    this.options.stores.toggleInspector(false);
  }
}
