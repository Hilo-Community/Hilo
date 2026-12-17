import type { OnboardingModalController } from "../../onboarding/index.js";
import type { AgentRegistryHost } from "../../settings/agents/agent-registry.js";
import { WorkspaceSidebar } from "../../sidebar/workspace-sidebar.js";
import type {
  CockpitAstSymbolItem,
  CockpitFileTreeNode,
  CockpitImpactedTestItem,
  CockpitStoreBundle,
} from "../../stores/index.js";
import { DEBUG_ICONS } from "../../theme/icons.js";
import { type ThinScrollbar, attachThinScrollbar } from "../../ui/thin-scrollbar.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import { createDebugSection } from "../inspector/debug-section.js";

export interface SidebarPanelsOptions {
  readonly stores: CockpitStoreBundle;
  readonly onboarding: OnboardingModalController;
  readonly openWorkspace?: () => Promise<readonly CockpitFileTreeNode[] | null>;
  readonly switchWorkspace?: (path: string) => Promise<readonly CockpitFileTreeNode[] | null>;
  readonly closeWorkspaceSessions?: (path: string) => Promise<void>;
  /** What a new session opens from the sidebar: a terminal panel, or an agent session. */
  readonly newSessionKind?: "terminal" | "agent";
  readonly agentRegistryHost?: AgentRegistryHost;
  readonly openSettings?: () => void;
}

/**
 * Zone 2: one panel per activity (sessions, debug, MCP). Every panel is built
 * once; updates only touch what changed, so focus survives them.
 */
export class SidebarPanels {
  readonly element: HTMLElement;
  private readonly projectControls: HTMLElement;
  private readonly sessions: HTMLElement;
  private readonly workspaceSidebar: WorkspaceSidebar;
  private readonly debug: HTMLElement;
  private readonly symbolsList: HTMLElement;
  private readonly impactedList: HTMLElement;
  private shownSymbols: readonly CockpitAstSymbolItem[] | null = null;
  private shownImpacted: readonly CockpitImpactedTestItem[] | null = null;
  private readonly mcp: HTMLElement;
  private readonly wizardButton: HTMLButtonElement;
  private readonly mcpSummary: HTMLElement;
  private readonly scrollbar: ThinScrollbar;

  constructor(
    doc: Document,
    private readonly options: SidebarPanelsOptions,
  ) {
    const { stores } = options;
    this.element = doc.createElement("aside");
    this.element.className =
      "hilo-zone-2-sidebar relative bg-sidebar border-y border-l border-r-0 border-sidebar-divider rounded-tl-[16px] rounded-bl-[16px] p-2.5 h-full";
    this.element.setAttribute("aria-label", UI_STRINGS.shell.sidebar);
    this.element.style.minWidth = "0";
    // The project controls stay fixed at the top; everything below them scrolls inside `scroll`
    // with the same thin overlay scrollbar as the file tree (the native one is hidden).
    this.element.style.overflow = "hidden";
    this.element.style.display = "flex";
    this.element.style.flexDirection = "column";
    const viewport = doc.createElement("div");
    viewport.className = "hilo-zone-2-viewport";
    const scroll = doc.createElement("div");
    scroll.className = "hilo-zone-2-scroll";

    this.projectControls = doc.createElement("div");
    this.projectControls.className = "sidebar-project-controls";
    this.sessions = doc.createElement("div");
    this.sessions.className = "sidebar-navigation";

    this.debug = doc.createElement("div");
    this.debug.className = "hilo-zone-2-debug flex flex-col";
    this.debug.setAttribute("aria-label", UI_STRINGS.debug.panel);
    this.symbolsList = doc.createElement("div");
    this.symbolsList.className = "hilo-ast-symbols-list";
    this.symbolsList.setAttribute("role", "list");
    this.symbolsList.dataset.empty = UI_STRINGS.debug.noSymbols;
    this.impactedList = doc.createElement("div");
    this.impactedList.className = "hilo-impacted-tests-list";
    this.impactedList.setAttribute("role", "list");
    this.impactedList.dataset.empty = UI_STRINGS.debug.noImpacted;
    this.debug.append(
      createDebugSection(doc, UI_STRINGS.debug.symbols, this.symbolsList),
      createDebugSection(doc, UI_STRINGS.debug.impactedTests, this.impactedList),
    );

    this.mcp = doc.createElement("div");
    this.mcp.className = "hilo-zone-2-mcp flex flex-col gap-2";
    this.mcp.setAttribute("aria-label", UI_STRINGS.mcp.panel);
    this.wizardButton = doc.createElement("button");
    this.wizardButton.type = "button";
    this.wizardButton.className = "hilo-open-onboarding-btn";
    this.wizardButton.addEventListener("click", () => {
      options.onboarding.setModalOpen(!options.onboarding.store.getState().modalOpen);
    });
    this.mcpSummary = doc.createElement("div");
    this.mcpSummary.className = "hilo-mcp-onboarding-summary";
    this.mcp.append(this.wizardButton, this.mcpSummary);

    scroll.append(this.sessions, this.debug, this.mcp);
    viewport.append(scroll);
    this.element.append(this.projectControls, viewport);
    this.scrollbar = attachThinScrollbar(viewport, scroll, "y");

    this.workspaceSidebar = new WorkspaceSidebar({
      controlsHost: this.projectControls,
      treeHost: this.sessions,
      stores,
      ...(options.openWorkspace ? { openWorkspace: options.openWorkspace } : {}),
      ...(options.switchWorkspace ? { switchWorkspace: options.switchWorkspace } : {}),
      ...(options.closeWorkspaceSessions
        ? { closeWorkspaceSessions: options.closeWorkspaceSessions }
        : {}),
      ...(options.newSessionKind ? { newSessionKind: options.newSessionKind } : {}),
      ...(options.agentRegistryHost ? { agentRegistryHost: options.agentRegistryHost } : {}),
      ...(options.openSettings ? { openSettings: options.openSettings } : {}),
    });
  }

  /** Opens the project picker, as the sidebar's "Open project" button does. */
  openProject(): Promise<void> {
    return this.workspaceSidebar.openProject();
  }

  openNewSession(): void {
    this.workspaceSidebar.openNewSession();
  }

  selectSession(projectPath: string, chatId: string): void {
    this.workspaceSidebar.selectSession(projectPath, chatId);
  }

  update(): void {
    const { stores } = this.options;
    const z1 = stores.activityStore.getState();
    const z2 = stores.sidebarStore.getState();
    this.element.dataset.sidebarOpen = String(z1.sidebarOpen);
    this.element.dataset.fileTreeAccessible = String(z1.fileTreeAccessible);
    this.element.dataset.activeSection = z1.activeSection;
    this.element.toggleAttribute("inert", !z1.sidebarOpen);

    const section = z1.activeSection === "search" ? "sessions" : z1.activeSection;
    this.show(this.projectControls, section === "sessions", "flex");
    this.show(this.sessions, section === "sessions", "block");
    this.show(this.debug, section === "debug", "flex");
    this.show(this.mcp, section === "mcp", "flex");

    if (section === "debug") this.updateDebug(z2.astSymbols, z2.impactedTests);
    if (section === "mcp") this.updateMcp();
  }

  destroy(): void {
    this.scrollbar.destroy();
    this.workspaceSidebar.destroy();
  }

  private show(el: HTMLElement, visible: boolean, display: string): void {
    el.hidden = !visible;
    el.style.display = visible ? display : "none";
  }

  /** The Debug section, where the debugger panel is placed above the AST lists. */
  get debugSection(): HTMLElement {
    return this.debug;
  }

  private updateDebug(
    symbols: readonly CockpitAstSymbolItem[],
    impacted: readonly CockpitImpactedTestItem[],
  ): void {
    const doc = this.debug.ownerDocument;
    if (symbols !== this.shownSymbols) {
      this.shownSymbols = symbols;
      this.symbolsList.dataset.symbolCount = String(symbols.length);
      this.symbolsList.replaceChildren(
        ...symbols.map((symbol) => {
          const row = doc.createElement("div");
          row.className = "hilo-ast-symbol-item";
          row.setAttribute("role", "listitem");
          row.dataset.symbolName = symbol.name;
          row.dataset.symbolKind = symbol.kind;
          row.dataset.confidence = symbol.confidence;
          row.title = `${symbol.kind} ${symbol.name} · ${symbol.confidence}`;
          const kind = doc.createElement("span");
          kind.className = "hilo-ast-symbol-kind";
          kind.textContent = symbol.kind;
          const name = doc.createElement("span");
          name.className = "hilo-ast-symbol-name";
          name.textContent = symbol.name;
          const line = doc.createElement("span");
          line.className = "hilo-ast-symbol-line";
          line.textContent = UI_STRINGS.debug.line(symbol.line);
          row.append(kind, name, line);
          return row;
        }),
      );
    }
    if (impacted !== this.shownImpacted) {
      this.shownImpacted = impacted;
      this.impactedList.dataset.impactedCount = String(impacted.length);
      this.impactedList.replaceChildren(
        ...impacted.map((test) => {
          const row = doc.createElement("div");
          row.className = "hilo-impacted-test-item";
          row.setAttribute("role", "listitem");
          row.dataset.testFilePath = test.testFilePath;
          row.dataset.coveredSymbol = test.coveredSymbol;
          row.dataset.confidence = test.confidence;
          row.title = `${test.testFilePath} ← ${test.coveredSymbol} · ${test.confidence}`;
          const icon = doc.createElement("span");
          icon.className = "hilo-impacted-test-icon";
          icon.innerHTML = DEBUG_ICONS.test;
          const path = doc.createElement("span");
          path.className = "hilo-impacted-test-path";
          path.textContent = test.testFilePath;
          const covered = doc.createElement("span");
          covered.className = "hilo-impacted-test-symbol";
          covered.textContent = test.coveredSymbol;
          row.append(icon, path, covered);
          return row;
        }),
      );
    }
  }

  private updateMcp(): void {
    const state = this.options.onboarding.store.getState();
    this.wizardButton.textContent = state.modalOpen
      ? UI_STRINGS.mcp.closeWizard
      : UI_STRINGS.mcp.openWizard;
    this.mcpSummary.dataset.keymapPreset = state.activeKeymapPreset;
    this.mcpSummary.dataset.colorTheme = state.colorTheme;
    this.mcpSummary.dataset.quarantinedCount = String(state.quarantinedMcpServers.length);
    this.mcpSummary.textContent = uiText.mcpSummary(
      state.activeKeymapPreset,
      state.colorTheme,
      state.quarantinedMcpServers.length,
    );
  }
}
