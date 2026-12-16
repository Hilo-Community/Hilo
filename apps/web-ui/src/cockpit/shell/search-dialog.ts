import { FOLDER_ICON, PLUS_ICON } from "../../sidebar/icons.js";
import type { CockpitSearchResultItem, CockpitStoreBundle } from "../../stores/index.js";
import { listProjects } from "../../stores/workspace-navigation.js";
import { fileTreeIconSvg } from "../../theme/file-tree-icons.js";
import { textInput } from "../../ui/text-input.js";
import { type ThinScrollbar, attachThinScrollbar } from "../../ui/thin-scrollbar.js";
import { UI_STRINGS } from "../../ui/ui-strings.js";
import { sessionIcon } from "../panels/session-presentation.js";

const FILTERS = ["all", "chats", "files"] as const;
type SearchFilter = (typeof FILTERS)[number];

interface SearchDialogOptions {
  readonly stores: CockpitStoreBundle;
  readonly searchWorkspace?: (query: string) => Promise<readonly CockpitSearchResultItem[]>;
  readonly openNewSession: () => void;
  readonly openProject?: () => void;
  readonly selectSession: (projectPath: string, chatId: string) => void;
  readonly openFile: (path: string) => void;
}

export class SearchDialog {
  readonly element: HTMLDialogElement;
  readonly overlay: HTMLElement;
  private backgroundElements: HTMLElement[] = [];
  private previousFocus: HTMLElement | null = null;
  private readonly input: HTMLInputElement;
  private readonly filters: HTMLElement;
  private filter: SearchFilter = "all";
  private readonly scrollbar: ThinScrollbar;
  private readonly results: HTMLElement;
  private readonly status: HTMLElement;
  private readonly unsubscribers: readonly (() => void)[];
  private timer: ReturnType<typeof setTimeout> | undefined;
  private sequence = 0;

  constructor(
    doc: Document,
    private readonly options: SearchDialogOptions,
  ) {
    this.element = doc.createElement("dialog");
    this.element.className = "hilo-search-dialog";
    this.element.setAttribute("aria-label", UI_STRINGS.search.panel);

    this.element.setAttribute("aria-modal", "true");
    this.overlay = doc.createElement("div");
    this.overlay.className = "hilo-search-overlay";
    this.overlay.hidden = true;
    this.overlay.append(this.element);

    const body = doc.createElement("div");
    body.className = "hilo-search-dialog-body";
    const header = doc.createElement("div");
    header.className = "hilo-search-dialog-header";
    this.input = textInput(doc);
    this.input.placeholder = UI_STRINGS.search.placeholder;
    this.input.setAttribute("aria-label", UI_STRINGS.search.input);
    this.input.maxLength = 2000;
    header.append(this.input);
    this.filters = doc.createElement("div");
    this.filters.className = "hilo-search-filters";
    this.filters.setAttribute("role", "group");
    this.filters.setAttribute("aria-label", UI_STRINGS.search.filter);
    for (const filter of FILTERS) {
      const button = doc.createElement("button");
      button.type = "button";
      button.textContent = UI_STRINGS.search[filter];
      button.dataset.filter = filter;
      button.addEventListener("click", () => {
        this.filter = filter;
        this.refreshResults();
      });
      this.filters.append(button);
    }
    this.status = doc.createElement("div");
    this.status.className = "hilo-search-dialog-status";
    this.status.setAttribute("role", "status");
    this.results = doc.createElement("div");
    this.results.className = "hilo-global-search-results";
    const viewport = doc.createElement("div");
    viewport.className = "hilo-search-results-viewport";
    viewport.append(this.results);
    body.append(header, this.filters, this.status, viewport);
    this.element.append(body);
    this.scrollbar = attachThinScrollbar(viewport, this.results, "y");

    this.input.addEventListener("input", () => {
      if (!this.element.open) return;
      const query = this.input.value.trim();
      if (!query) {
        this.runSearch();
        return;
      }
      this.cancelPending();
      this.renderResults([], query, true);
      this.timer = setTimeout(() => this.runSearch(), 180);
    });
    this.input.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      this.runSearch();
    });
    this.element.addEventListener("keydown", (event) => this.navigateResults(event), true);
    this.element.addEventListener("keydown", (event) => {
      event.stopPropagation();
      if (event.key === "Tab") this.trapFocus(event);
      if (event.key === "Escape" && !event.isComposing && !event.defaultPrevented) {
        event.preventDefault();
        this.close();
      }
    });
    this.element.addEventListener("cancel", (event) => {
      event.preventDefault();
      this.close();
    });
    this.overlay.addEventListener("click", (event) => {
      if (event.target === this.overlay) this.close();
    });

    this.unsubscribers = [
      options.stores.sidebarStore.subscribeSelector(
        (state) => state.searchResults,
        () => this.refreshResults(),
      ),
      options.stores.navigation.subscribeSelector(
        (state) => state.projectPath,
        () => {
          this.close();
          options.stores.setGlobalSearchResults("", []);
        },
      ),
    ];
  }

  open(): void {
    if (this.element.open) return;
    const { searchQuery } = this.options.stores.sidebarStore.getState();
    if (this.input.value !== searchQuery) this.input.value = searchQuery;
    this.refreshResults();
    const active = this.element.ownerDocument.activeElement;
    this.previousFocus = active instanceof HTMLElement ? active : null;
    this.backgroundElements = Array.from(this.overlay.parentElement?.children ?? []).filter(
      (child): child is HTMLElement =>
        child instanceof HTMLElement && child !== this.overlay && !child.inert,
    );
    for (const child of this.backgroundElements) child.inert = true;
    this.overlay.hidden = false;
    this.element.show();
    this.scrollbar.update();
    this.input.focus();
  }

  destroy(): void {
    this.close();
    for (const unsubscribe of this.unsubscribers) unsubscribe();
    this.scrollbar.destroy();
    this.overlay.remove();
  }

  private close(): void {
    this.cancelPending();
    if (!this.element.open) return;
    this.element.close();
    this.overlay.hidden = true;
    for (const child of this.backgroundElements) child.inert = false;
    this.backgroundElements = [];
    this.previousFocus?.focus();
    this.previousFocus = null;
  }

  private trapFocus(event: KeyboardEvent): void {
    const controls = Array.from(
      this.element.querySelectorAll<HTMLElement>("input, button:not([disabled])"),
    );
    const first = controls[0];
    const last = controls.at(-1);
    if (event.shiftKey && event.target === first) {
      event.preventDefault();
      last?.focus();
    } else if (!event.shiftKey && event.target === last) {
      event.preventDefault();
      first?.focus();
    }
  }

  private cancelPending(): void {
    clearTimeout(this.timer);
    this.sequence++;
  }

  private runSearch(): void {
    this.cancelPending();
    const { stores, searchWorkspace } = this.options;
    const query = this.input.value.trim();
    if (!query || !searchWorkspace) {
      stores.runGlobalSearch(query);
      return;
    }
    const sequence = this.sequence;
    const project = stores.navigation.getState().projectPath;
    const isCurrent = () =>
      sequence === this.sequence && project === stores.navigation.getState().projectPath;
    this.renderResults([], query, true);
    void searchWorkspace(query)
      .then((hits) => {
        if (isCurrent()) stores.setGlobalSearchResults(query, hits);
      })
      .catch(() => {
        if (!isCurrent()) return;
        this.renderResults([], query);
        if (this.filter !== "chats") this.status.textContent = UI_STRINGS.search.failed;
      });
  }

  private refreshResults(): void {
    const { searchQuery, searchResults } = this.options.stores.sidebarStore.getState();
    const query = this.element.open ? this.input.value.trim() : searchQuery;
    this.renderResults(query === searchQuery ? searchResults : [], query, query !== searchQuery);
  }

  private renderResults(
    hits: readonly CockpitSearchResultItem[],
    query: string,
    pending = false,
  ): void {
    for (const button of this.filters.querySelectorAll("button")) {
      button.setAttribute("aria-pressed", String(button.dataset.filter === this.filter));
    }
    const sections: HTMLElement[] = [];
    if (!query && this.filter === "all") sections.push(this.renderActions());
    if (this.filter !== "files") {
      const chats = this.chatSuggestions(query);
      if (chats.length) sections.push(this.createSection(UI_STRINGS.search.chats, chats));
    }
    if (this.filter !== "chats") {
      const files = this.fileSuggestions(query, hits);
      if (files.length) sections.push(this.createSection(UI_STRINGS.search.files, files));
    }
    this.results.replaceChildren(...sections);
    this.status.textContent =
      pending && this.filter !== "chats"
        ? UI_STRINGS.search.searching
        : sections.length
          ? ""
          : UI_STRINGS.search.empty;
    this.scrollbar.update();
  }

  private fileSuggestions(
    query: string,
    hits: readonly CockpitSearchResultItem[],
  ): HTMLButtonElement[] {
    const doc = this.element.ownerDocument;
    const pathsWithHits = new Set(hits.map((hit) => hit.filePath));
    const files = this.options.stores.sidebarStore
      .getState()
      .fileTree.filter(
        (file) =>
          !file.isDirectory &&
          !pathsWithHits.has(file.path) &&
          file.path.toLowerCase().includes(query.toLowerCase()),
      )
      .slice(0, query ? 12 : 4)
      .map((file) =>
        this.createSuggestion(
          file.name,
          fileTreeIconSvg(file.name),
          () => this.options.openFile(file.path),
          file.path === file.name ? "" : file.path,
        ),
      );
    return [
      ...files,
      ...hits.map((hit) => {
        const row = doc.createElement("button");
        row.type = "button";
        row.className = "hilo-search-result-item";
        row.dataset.filePath = hit.filePath;
        row.dataset.line = String(hit.line);
        row.dataset.freshness = hit.freshness;
        row.dataset.secretsRedacted = String(hit.secretsRedacted);
        const path = doc.createElement("span");
        const freshness =
          hit.freshness === "LiveUnsavedBuffer"
            ? UI_STRINGS.search.unsavedBuffer
            : UI_STRINGS.search.disk;
        path.textContent = `${hit.filePath}:${hit.line} · ${freshness}`;
        const snippet = doc.createElement("span");
        snippet.textContent = hit.snippet;
        row.append(path, snippet);
        row.addEventListener("click", () => {
          this.close();
          this.options.openFile(hit.filePath);
        });
        return row;
      }),
    ];
  }

  private renderActions(): HTMLElement {
    const { openNewSession, openProject } = this.options;
    const actions = [this.createSuggestion(UI_STRINGS.chat.newSession, PLUS_ICON, openNewSession)];
    if (openProject) {
      actions.push(
        this.createSuggestion(UI_STRINGS.sidebar.openProjectMenu, FOLDER_ICON, openProject),
      );
    }
    return this.createSection(UI_STRINGS.search.quickActions, actions);
  }

  private chatSuggestions(query: string): HTMLButtonElement[] {
    const { stores, selectSession } = this.options;
    const projects = listProjects(stores.navigation.getState());
    const pathByChat = new Map<string, string>();
    for (const project of projects) {
      for (const group of project.groups) {
        for (const chatId of group.chatIds) pathByChat.set(chatId, project.path);
      }
    }
    return stores.sessionsStore
      .getState()
      .chats.filter(
        (chat) =>
          pathByChat.has(chat.chatId) && chat.title.toLowerCase().includes(query.toLowerCase()),
      )
      .sort((a, b) => (b.lastActiveAt ?? 0) - (a.lastActiveAt ?? 0))
      .slice(0, query ? 12 : 5)
      .map((chat) => {
        const projectPath = pathByChat.get(chat.chatId) ?? "";
        const project = projectPath.split(/[\\/]/).filter(Boolean).at(-1) ?? "";
        return this.createSuggestion(
          chat.title,
          sessionIcon(chat),
          () => selectSession(projectPath, chat.chatId),
          project,
        );
      });
  }

  private createSection(label: string, rows: readonly HTMLButtonElement[]): HTMLElement {
    const doc = this.element.ownerDocument;
    const section = doc.createElement("section");
    const heading = doc.createElement("h2");
    heading.className = "hilo-search-suggestion-heading";
    heading.textContent = label;
    section.append(heading, ...rows);
    return section;
  }

  private createSuggestion(
    title: string,
    icon: string | null,
    run: () => void,
    detail = "",
  ): HTMLButtonElement {
    const doc = this.element.ownerDocument;
    const row = doc.createElement("button");
    row.type = "button";
    row.className = "hilo-search-suggestion";
    const mark = doc.createElement("span");
    mark.className = "hilo-search-suggestion-icon";
    mark.setAttribute("aria-hidden", "true");
    if (icon) mark.innerHTML = icon;
    else mark.classList.add("hilo-search-suggestion-dot");
    const label = doc.createElement("span");
    label.textContent = title;
    row.append(mark, label);
    if (detail) {
      const metadata = doc.createElement("span");
      metadata.className = "hilo-search-suggestion-detail";
      metadata.textContent = detail;
      row.append(metadata);
    }
    row.addEventListener("click", () => {
      this.close();
      run();
    });
    return row;
  }

  private navigateResults(event: KeyboardEvent): void {
    if (event.isComposing || (event.key !== "ArrowDown" && event.key !== "ArrowUp")) return;
    const rows = [...this.results.querySelectorAll("button")];
    if (!rows.length) return;
    const index = rows.findIndex((row) => row === event.target);
    if (index < 0 && event.target !== this.input) return;
    event.preventDefault();
    event.stopPropagation();
    const next = rows[index + (event.key === "ArrowDown" ? 1 : -1)];
    if (next) next.focus();
    else this.input.focus();
  }
}
