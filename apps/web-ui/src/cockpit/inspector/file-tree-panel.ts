import {
  EXPLORER_ROW_HEIGHT_PX,
  type ExplorerTreeOptions,
  ExplorerTreeRenderer,
  visibleExplorerNodes,
} from "../../explorer/explorer-tree.js";
import type { CockpitFileTreeNode } from "../../stores/index.js";
import { textInput } from "../../ui/text-input.js";
import { type ThinScrollbar, attachThinScrollbar } from "../../ui/thin-scrollbar.js";
import { UI_STRINGS } from "../../ui/ui-strings.js";

const DEFAULT_VIEWPORT_HEIGHT_PX = 600;

export interface FileTreePanelOptions {
  /** Extra class on the root element, to place and style each instance. */
  readonly className: string;
  readonly withFilter: boolean;
  readonly label?: string;
  readonly filterLabel?: string;
  readonly emptyLabel?: string;
  readonly onOpenFile: (node: CockpitFileTreeNode) => void;
  /** Replaces the "No project open" message, e.g. with an "Open folder" button. */
  readonly emptyAction?: { readonly label: string; readonly run: () => Promise<void> };
  /** A button next to the filter (hiding the tree, for instance); `update` refreshes its look. */
  readonly headerAction?: {
    readonly run: () => void;
  };
  /** Called (at most once per frame) after the user scrolls the tree. */
  readonly onScroll?: (scrollTopPx: number, viewportHeightPx: number) => void;
}

/** Files whose path matches `filter` plus the folders that lead to them. */
export function filterFileTree(
  nodes: readonly CockpitFileTreeNode[],
  filter: string,
): readonly CockpitFileTreeNode[] {
  const needle = filter.trim().toLowerCase();
  if (!needle) return nodes;
  const matching = nodes.filter(
    (node) => !node.isDirectory && node.path.toLowerCase().includes(needle),
  );
  const keep = new Set(matching.map((node) => node.path));
  for (const node of matching) {
    const parts = node.path.split("/");
    for (let i = 1; i < parts.length; i += 1) keep.add(parts.slice(0, i).join("/"));
  }
  return nodes.filter((node) => keep.has(node.path));
}

/**
 * The project file tree used everywhere it appears (sidebar and inspector): optional filter,
 * collapsible folders, sticky parent folders, virtualized rows and the thin scrollbar.
 * Folders start closed; each instance keeps its own scroll position, filter and folder choices.
 */
export class FileTreePanel {
  readonly element: HTMLElement;
  private readonly filterEl: HTMLInputElement | null = null;
  /** The button of `headerAction`, so its owner can set its icon and label. */
  actionButton: HTMLButtonElement | null = null;
  private readonly scrollEl: HTMLElement;
  private readonly treeEl: HTMLElement;
  private readonly stickyEl: HTMLElement;
  private readonly renderer = new ExplorerTreeRenderer();
  private readonly scrollbar: ThinScrollbar;
  private collapsed = new Set<string>();
  private directories = new Set<string>();
  private filter = "";
  private reviewChanges: ExplorerTreeOptions["reviewChanges"];
  private nodes: readonly CockpitFileTreeNode[] = [];
  private activePath = "";
  private scrollTopPx = 0;
  private viewportHeightPx = DEFAULT_VIEWPORT_HEIGHT_PX;
  private shown: {
    readonly nodes: readonly CockpitFileTreeNode[];
    readonly options: ExplorerTreeOptions;
  } | null = null;
  private scrollFrame = 0;
  private resizeObserver: ResizeObserver | null = null;

  constructor(
    doc: Document,
    private readonly options: FileTreePanelOptions,
  ) {
    this.element = doc.createElement("div");
    this.element.className = `hilo-file-tree-panel ${options.className}`;
    this.element.setAttribute("aria-label", options.label ?? UI_STRINGS.files.tree);

    if (options.withFilter) {
      const filterEl = textInput(doc, "hilo-file-tree-filter");
      filterEl.type = "search";
      filterEl.placeholder = UI_STRINGS.files.filter;
      filterEl.setAttribute("aria-label", options.filterLabel ?? UI_STRINGS.files.filterLabel);
      filterEl.addEventListener("input", () => {
        this.filter = filterEl.value;
        this.setScrollTop(0);
        this.render();
      });
      filterEl.addEventListener("keydown", (event: KeyboardEvent) => {
        if (event.key !== "Escape" || !filterEl.value) return;
        event.stopPropagation();
        filterEl.value = "";
        filterEl.dispatchEvent(new Event("input"));
      });
      this.filterEl = filterEl;
      if (options.headerAction) {
        const row = doc.createElement("div");
        row.className = "hilo-file-tree-header";
        const action = doc.createElement("button");
        action.type = "button";
        action.className = "hilo-file-tree-action";
        action.addEventListener("click", options.headerAction.run);
        this.actionButton = action;
        row.append(filterEl, action);
        this.element.append(row);
      } else {
        this.element.append(filterEl);
      }
    }

    const viewport = doc.createElement("div");
    viewport.className = "hilo-file-tree-viewport";
    this.scrollEl = doc.createElement("div");
    this.scrollEl.className = "hilo-file-tree-scroll";
    this.treeEl = doc.createElement("div");
    this.treeEl.className = "hilo-file-tree";
    this.scrollEl.append(this.treeEl);
    this.stickyEl = doc.createElement("div");
    this.stickyEl.className = "hilo-file-tree-sticky";
    this.stickyEl.hidden = true;
    viewport.append(this.scrollEl, this.stickyEl);
    this.element.append(viewport);
    this.scrollbar = attachThinScrollbar(viewport, this.scrollEl, "y");

    this.scrollEl.addEventListener("scroll", () => {
      this.scrollTopPx = this.scrollEl.scrollTop;
      this.renderSticky();
      if (this.scrollFrame) return;
      this.scrollFrame = requestAnimationFrame(() => {
        this.scrollFrame = 0;
        this.viewportHeightPx = this.scrollEl.clientHeight || this.viewportHeightPx;
        this.render();
        this.options.onScroll?.(this.scrollTopPx, this.viewportHeightPx);
      });
    });
    // The rows drawn depend on the viewport's height, which is only known once the panel is laid
    // out (and changes with the window): without this the tree draws as many rows as the
    // default height until the first scroll, and the rest of the list looks cut off.
    if (typeof ResizeObserver !== "undefined") {
      this.resizeObserver = new ResizeObserver(() => {
        const height = this.scrollEl.clientHeight;
        if (height > 0 && height !== this.viewportHeightPx) {
          this.viewportHeightPx = height;
          this.render();
          this.options.onScroll?.(this.scrollTopPx, this.viewportHeightPx);
        }
      });
      this.resizeObserver.observe(this.scrollEl);
    }
    this.render();
  }

  focusFilter(): void {
    this.filterEl?.focus();
  }

  update(
    nodes: readonly CockpitFileTreeNode[],
    activePath: string,
    reviewChanges?: ExplorerTreeOptions["reviewChanges"],
  ): void {
    if (nodes !== this.nodes) {
      const directories = new Set(
        nodes.filter((node) => node.isDirectory).map((node) => node.path),
      );
      // Refreshing preserves manual choices, while newly discovered folders start closed.
      this.collapsed = new Set(
        [...directories].filter((path) => !this.directories.has(path) || this.collapsed.has(path)),
      );
      this.directories = directories;
    }
    this.nodes = nodes;
    this.activePath = activePath;
    this.reviewChanges = reviewChanges;
    this.render();
  }

  /** Programmatic scroll (also used by tests, where there is no layout). */
  scrollTo(scrollTopPx: number, viewportHeightPx = this.viewportHeightPx): void {
    this.viewportHeightPx = viewportHeightPx;
    this.setScrollTop(scrollTopPx);
    this.render();
  }

  /** Closes all folders and clears the filter and scroll position on a project switch. */
  reset(): void {
    this.collapsed = new Set(this.directories);
    this.filter = "";
    if (this.filterEl) this.filterEl.value = "";
    this.setScrollTop(0);
    this.render();
  }

  reportError(message: string): void {
    this.element.title = message;
  }

  destroy(): void {
    this.resizeObserver?.disconnect();
    if (this.scrollFrame) cancelAnimationFrame(this.scrollFrame);
    this.scrollbar.destroy();
  }

  private setScrollTop(scrollTopPx: number): void {
    this.scrollTopPx = scrollTopPx;
    this.scrollEl.scrollTop = scrollTopPx;
  }

  private showMessage(text: string): void {
    const doc = this.treeEl.ownerDocument;
    const action = this.options.emptyAction;
    if (this.nodes.length === 0 && action) {
      const button = doc.createElement("button");
      button.type = "button";
      button.className = "hilo-open-workspace-btn";
      button.textContent = action.label;
      button.addEventListener("click", () => {
        button.disabled = true;
        button.textContent = UI_STRINGS.files.opening;
        void action
          .run()
          .catch((error: unknown) => {
            button.textContent =
              error instanceof Error ? error.message : UI_STRINGS.files.openFailed;
            button.title = button.textContent;
          })
          .finally(() => {
            button.disabled = false;
            if (button.textContent === UI_STRINGS.files.opening) button.textContent = action.label;
          });
      });
      this.treeEl.replaceChildren(button);
    } else {
      const empty = doc.createElement("p");
      empty.className = "hilo-file-tree-empty";
      empty.textContent = text;
      this.treeEl.replaceChildren(empty);
    }
    this.shown = null;
    this.stickyEl.hidden = true;
  }

  private render(): void {
    if (this.nodes.length === 0) {
      this.showMessage(this.options.emptyLabel ?? UI_STRINGS.files.noProject);
      return;
    }
    const filtering = this.filter.trim() !== "";
    const matched = filterFileTree(this.nodes, this.filter);
    if (matched.length === 0) {
      this.showMessage(UI_STRINGS.files.noMatch);
      return;
    }
    // While filtering, every folder on the way to a match stays open.
    const nodes = filtering ? matched : visibleExplorerNodes(matched, this.collapsed);
    const options: ExplorerTreeOptions = {
      activePath: this.activePath,
      label: this.options.label ?? UI_STRINGS.files.tree,
      ...(this.reviewChanges ? { reviewChanges: this.reviewChanges } : {}),
      collapsed: filtering ? new Set<string>() : this.collapsed,
      onOpenFile: (node) => this.options.onOpenFile(node),
      onToggleDirectory: (node) => {
        if (!this.collapsed.delete(node.path)) this.collapsed.add(node.path);
        this.render();
      },
    };
    this.renderer.renderInto(this.treeEl, nodes, this.scrollTopPx, this.viewportHeightPx, options);
    this.shown = { nodes, options };
    this.renderSticky();
  }

  /** Pins the parent folders of the first visible row; driven by the real scroll position. */
  private renderSticky(): void {
    if (!this.shown) {
      this.stickyEl.hidden = true;
      return;
    }
    this.renderer.renderSticky(
      this.stickyEl,
      this.shown.nodes,
      this.scrollTopPx,
      this.shown.options,
      (index, level) => {
        // Put the folder right below the rows still pinned above it.
        this.setScrollTop(Math.max(0, (index - level) * EXPLORER_ROW_HEIGHT_PX));
        this.render();
      },
    );
  }
}
