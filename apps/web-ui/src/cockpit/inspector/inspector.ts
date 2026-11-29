import type { HiloEditorView } from "@hilo/editor-cm6";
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

/** The key of the Changes tab: never a file path (paths cannot hold a NUL). */
export const REVIEW_TAB_KEY = "\u0000hilo-review";
const REVIEW_TAB_ICON =
  '<svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" aria-hidden="true"><rect x="2.5" y="2.5" width="11" height="11" rx="2.5"/><path d="M8 5v4M6 7h4M6 11h4"/></svg>';

export interface InspectorOptions {
  readonly stores: CockpitStoreBundle;
  readonly preferences?: UiPreferences;
  readonly editorView: HiloEditorView;
  readonly header: HTMLElement;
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
  private readonly reviewHost: HTMLElement;
  /** Judge progress and "ready for review" notices, above the editor. */
  readonly judgeBanner: HTMLElement;
  private review: JudgeReviewPanel | null = null;
  /** The Changes tab is in the strip (closing it puts the review away until it is asked for). */
  private reviewTabOpen = false;
  /** The Changes tab is the selected one: the review is shown and the editor hidden. */
  private reviewActive = false;
  private readonly empty: HTMLElement;
  private readonly tabs: HeaderTabs;
  private editorScrollbar: ThinScrollbar | null = null;
  /**
   * The file tree can be hidden: the editor then takes the whole panel and the tree slides in
   * over it while the pointer is on its edge, with a button to keep it visible again.
   */
  private readonly preferences: UiPreferences;
  private readonly unsubscribePreferences: () => void;
  private readonly body: HTMLElement;
  private readonly treeEdge: HTMLButtonElement;
  /** Files opened in this group, in opening order. They accumulate until closed. */
  private openTabs: string[] = [];
  /** Set when no file is shown; cleared as soon as another file is opened. */
  private closedDocId: string | null = null;
  private projectPath: string;
  private groupId: string;
  /** Open tabs and the shown file of every project/group that is not the active one. */
  private readonly tabsByScope = new Map<string, { tabs: string[]; active: string | null }>();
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

    this.reviewHost = doc.createElement("div");
    this.reviewHost.className = "hilo-zone-4-review-host";
    this.reviewHost.hidden = true;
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
      this.reviewHost,
      this.empty,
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
        if (this.review?.selectFile(node.path)) return;
        this.leaveReview();
        void this.openFile(node.path, (message) => this.tree.reportError(message));
      },
      onScroll: options.onTreeScroll,
      headerAction: { run: () => this.toggleTree() },
    });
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
    this.body.append(editorColumn, this.treeEdge, this.tree.element);
    this.element.append(this.body);
    this.preferences = options.preferences ?? new UiPreferences(browserStorage(doc));
    this.unsubscribePreferences = this.preferences.subscribeSelector(
      (state) => state.treeHidden,
      () => this.applyTreeHidden(),
    );
    this.applyTreeHidden();

    this.tabs = new HeaderTabs(doc, options.header, {
      ariaLabel: UI_STRINGS.shell.openFiles,
      dataKey: "path",
      closeLabel: uiText.closeTab,
      unsavedLabel: UI_STRINGS.editor.unsaved,
      onSelect: (path) => {
        if (path === REVIEW_TAB_KEY) {
          this.syncReviewFile();
          return;
        }
        this.leaveReview();
        void this.openFile(path);
      },
      onClose: (path) => {
        if (path === REVIEW_TAB_KEY) this.dismissReview();
        else this.requestCloseTab(path);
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
    const treeHidden = !this.isShowingReview() && this.isTreeHidden();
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
      this.closedDocId = null;
      this.loadedPaths.add(z4.activeDocumentId);
      if (!this.openTabs.includes(z4.activeDocumentId)) {
        this.openTabs = [...this.openTabs, z4.activeDocumentId];
      }
    }
    const noFile = this.closedDocId !== null;
    // With no file shown (empty group, last tab closed) nothing of the previous file may linger.
    this.element.dataset.syncedChatId = z4.syncedChatId;
    this.element.dataset.activeDocumentId = noFile ? "" : z4.activeDocumentId;
    this.element.dataset.activeInspectorTab = z4.activeInspectorTab;
    this.element.dataset.unsavedChanges = String(!noFile && z4.hasUnsavedChanges);
    this.element.dataset.recoveredFromWal = String(z4.recoveredFromWal);
    this.renderTabs(noFile ? null : z4.activeDocumentId);
    this.applyTreeHidden();

    const wasHidden = this.editorHost.style.display === "none";
    this.previewHost.style.display = "none";
    // The review is its own view: the editor is hidden (never unmounted) while it is shown.
    const reviewing = this.isShowingReview();
    this.editorHost.style.display = noFile || reviewing ? "none" : "block";
    this.reviewHost.hidden = !reviewing;
    this.empty.hidden = !noFile || reviewing;
    if (!noFile && wasHidden) this.options.editorView.getEditorView().requestMeasure();
    this.updateTree();
  }

  /**
   * Opens a Judge review in its own Changes tab and selects it. The editor stays mounted (hidden)
   * and the file tabs keep showing the editor.
   */
  showReview(content: HTMLElement, panel: JudgeReviewPanel): void {
    this.reviewHost.replaceChildren(content);
    this.review = panel;
    this.options.stores.toggleInspector(true);
    this.syncReviewFile();
  }

  /** Selects the Changes tab (reopening it): a file of the review was picked, or Accept ran. */
  syncReviewFile(): void {
    if (!this.review) return;
    this.reviewTabOpen = true;
    this.reviewActive = true;
    this.update();
  }

  /** Leaves the review for the editor, showing `path` there; a marked file brings it back. */
  revealFile(path: string): void {
    this.leaveReview();
    void this.openFile(path);
  }

  /** Another tab was selected: the Changes tab stays in the strip. */
  private leaveReview(): void {
    if (!this.reviewActive) return;
    this.reviewActive = false;
    this.update();
  }

  /** Closes the Changes tab; a marked file in the tree or "Open review" brings it back. */
  dismissReview(): void {
    this.reviewTabOpen = false;
    this.reviewActive = false;
    this.update();
  }

  /** Clears a review that is finished or belongs to the previous project. */
  closeReview(): void {
    if (!this.review) return;
    this.reviewHost.replaceChildren();
    this.review = null;
    this.reviewTabOpen = false;
    this.reviewActive = false;
    this.update();
  }

  isShowingReview(): boolean {
    return this.review !== null && this.reviewTabOpen && this.reviewActive;
  }

  updateTree(): void {
    const { stores } = this.options;
    // No selected row while no file is shown.
    const active = this.isShowingReview()
      ? (this.review?.selectedPath ?? "")
      : this.closedDocId === null
        ? stores.zone4.getState().activeDocumentId
        : "";
    this.tree.update(stores.zone2.getState().fileTree, active, this.review?.fileChanges);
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
      tabs: this.openTabs,
      active: this.closedDocId === null ? activeId : null,
    });

    const projectChanged = projectPath !== this.projectPath;
    if (projectChanged) {
      const unsaved = new Map<string, string>();
      const prefix = `${this.projectPath}\u0000`;
      for (const [key, scope] of this.tabsByScope) {
        if (!key.startsWith(prefix)) continue;
        for (const path of scope.tabs) {
          const content = stores.getDocumentContent(path);
          if (content !== undefined && stores.isDocumentUnsaved(path)) unsaved.set(path, content);
        }
      }
      this.unsavedByProject.set(this.projectPath, unsaved);
    }

    this.projectPath = projectPath;
    this.groupId = groupId;
    this.openRequest += 1;
    const saved = this.tabsByScope.get(this.scopeKey());
    this.openTabs = saved?.tabs ?? [];
    if (projectChanged) {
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
    if (saved?.active) void this.openFile(saved.active);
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
    const { stores, readWorkspaceFile } = this.options;
    this.openRequest += 1;
    const request = this.openRequest;
    const show = (content?: string) => {
      this.closedDocId = null;
      this.loadedPaths.add(path);
      if (!this.openTabs.includes(path)) this.openTabs = [...this.openTabs, path];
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
    this.unsubscribePreferences();
    this.tabs.destroy();
    this.tree.destroy();
    this.editorScrollbar?.destroy();
  }

  private renderTabs(activePath: string | null): void {
    const { stores } = this.options;
    const reviewing = this.isShowingReview();
    const files = this.openTabs.map((path): HeaderTabSpec => {
      const name = path.split("/").pop() || path;
      return {
        key: path,
        label: name,
        title: path,
        icon: { svg: fileTreeIconSvg(name), className: fileTreeIconColor(name) },
        selected: !reviewing && path === activePath,
        unsaved: stores.isDocumentUnsaved(path),
      };
    });
    const review = this.review;
    const changes: HeaderTabSpec[] =
      review && this.reviewTabOpen
        ? [
            {
              key: REVIEW_TAB_KEY,
              label: UI_STRINGS.editor.changesTab,
              title: uiText.changesTabTitle(review.fileChanges.size),
              icon: { svg: REVIEW_TAB_ICON, className: "hilo-review-tab-icon" },
              selected: reviewing,
              data: { reviewTab: "true", validationState: review.review.verdict },
            },
          ]
        : [];
    this.tabs.update([...changes, ...files]);
  }

  /** Closes a tab; one with unsaved changes first asks whether to save, discard or keep it. */
  private requestCloseTab(path: string): void {
    const { stores } = this.options;
    if (!stores.isDocumentUnsaved(path)) {
      this.closeTab(path);
      return;
    }
    const name = path.split("/").pop() || path;
    void askUnsavedChoice(this.element, name).then(async (choice) => {
      if (choice === "cancel") return;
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
      this.closeTab(path);
    });
  }

  private closeTab(path: string): void {
    const index = this.openTabs.indexOf(path);
    if (index < 0) return;
    this.openTabs = this.openTabs.filter((item) => item !== path);
    const activeId = this.options.stores.zone4.getState().activeDocumentId;
    if (path !== activeId || this.closedDocId !== null) {
      this.update();
      return;
    }
    const next = this.openTabs[index] ?? this.openTabs[index - 1];
    if (next) {
      void this.openFile(next);
    } else {
      this.closedDocId = path;
      this.update();
    }
  }
}
