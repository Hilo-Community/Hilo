import type { ChatNote } from "../../agent/panel.js";
import { type LayoutNode, panel, panelIds, reconcileLayout } from "../../layout/layout-tree.js";
import { SPINNER_ICON } from "../../settings/agents/agent-marks.js";
import type { AgentRegistryHost, InstalledAgent } from "../../settings/agents/agent-registry.js";
import { MORE_ICON, PLUS_ICON } from "../../sidebar/icons.js";
import { SidebarMenu, type SidebarMenuAction } from "../../sidebar/sidebar-menu.js";
import { sessionDisplayTitle } from "../../sidebar/sidebar-row.js";
import {
  type CockpitChatMessage,
  type CockpitChatTab,
  type CockpitStoreBundle,
  HILO_DESIGN_TOKENS,
  resolveGroupLayout,
  resolveGroupMaximized,
} from "../../stores/index.js";
import { readStartupPreferences } from "../../stores/preferences/startup-preferences.js";
import { SETTINGS_ICON } from "../../theme/icons.js";
import type { NativeChatHost } from "../../ui/chat-composer.js";
import { ChatScroll } from "../../ui/chat-scroll.js";
import { reconcile } from "../../ui/dom-utils.js";
import { attachMarquee } from "../../ui/marquee.js";
import { renderChatMessage } from "../../ui/stream-renderer.js";
import { UI_STRINGS, uiText } from "../../ui/ui-strings.js";
import { type HeaderTabSpec, HeaderTabs } from "./header-tabs.js";
import {
  type LayoutHandleHost,
  applySizes,
  createSeparator,
  layoutShape,
} from "./layout-handles.js";
import { NewPanelMenu } from "./new-panel-menu.js";
import { PanelDrag } from "./panel-drag.js";
import { MAXIMIZE_ICON, SPLIT_DOWN_ICON, SPLIT_RIGHT_ICON } from "./panel-icons.js";
import {
  type PanelShortcutAction,
  panelShortcutAction,
  settingsShortcutLabel,
  shortcutLabel,
} from "./panel-shortcuts.js";
import {
  type AgentPanelServices,
  SessionPanels,
  type SessionTerminalServices,
} from "./session-panels.js";
import { sessionIcon, sessionStatusDot, sessionTitle } from "./session-presentation.js";

/** The icon of a session's header tab: the terminal glyph, the Codex mark, or its state glyph. */
function tabIcon(chat: CockpitChatTab, stateGlyph: string): { svg: string } | { text: string } {
  const icon = sessionIcon(chat);
  if (icon) return { svg: icon };
  return { text: stateGlyph };
}

// Keep the public host options type compatible; the session owner defines its contract.
export type { SessionTerminalServices as ChatGridTerminals } from "./session-panels.js";

/** An entry of a panel's menu; `id` when a keyboard shortcut also runs it. */
type PanelMenuAction = SidebarMenuAction & { readonly id?: PanelShortcutAction };

interface ChatCellNodes {
  readonly el: HTMLElement;
  readonly header: HTMLElement;
  readonly title: HTMLElement;
  /** The mark of the agent (Codex) before the title, and the text after it. */
  readonly titleIcon: HTMLElement;
  readonly titleStatusDot: HTMLElement;
  readonly titleText: HTMLElement;
  readonly splitRight: HTMLButtonElement;
  readonly splitDown: HTMLButtonElement;
  readonly maximize: HTMLButtonElement;
  /** The three-dots button of the panel's menu (reload, sign-in, settings, close). */
  readonly more: HTMLButtonElement;
  readonly logs: HTMLElement;
  readonly kind: "agent" | "terminal";
}

interface Transcript {
  scroll: ChatScroll;
  rows: Map<string, { message: CockpitChatMessage; element: HTMLElement }>;
  messages?: readonly CockpitChatMessage[];
}

const TIP_INTERVAL_MS = 8000;

/**
 * Session workspace: a header tab per session of the active group, and the panels of that group arranged
 * by its layout tree (any number of panels). Tabs and cells are keyed (by group and chat id) and updated in
 * place, so token streaming does not rebuild anything. The split containers are only rebuilt
 * when the shape of the layout changes; a resize just updates the sizes.
 */
export class ChatGrid {
  readonly element: HTMLElement;
  private readonly grid: HTMLElement;
  private settingsOpen = false;
  private settingsActive = false;
  private readonly tabs: HeaderTabs;
  private readonly cells = new Map<string, ChatCellNodes>();
  private readonly empty: HTMLElement;
  private readonly addButton: HTMLButtonElement;
  private readonly emptyAdd: HTMLButtonElement;
  private readonly emptyOpenProject: HTMLButtonElement;
  private readonly emptyText: HTMLElement;
  private readonly emptyTip: HTMLElement;
  private tipIndex = 0;
  private stopTips: (() => void) | undefined;
  private layoutRoot: HTMLElement | null = null;
  private layoutShape = "";
  /** The layout on screen and the group it belongs to (what a drag starts from and saves into). */
  private shownLayout: LayoutNode | null = null;
  private shownGroupId: string | null = null;
  /** The session shown alone in the active tab, if any. */
  private maximizedId: string | null = null;
  /** What the enabled/disabled state of the creation buttons was computed for. */
  private actionsKey = "";
  private readonly resizeObserver: ResizeObserver | null;
  private readonly transcripts = new Map<string, Transcript>();
  private readonly sessionPanels: SessionPanels;
  private readonly newPanelMenu: NewPanelMenu;
  private readonly stopOpenRequests: (() => void) | undefined;
  private readonly stopPanelShortcuts: () => void;
  private focusedTerminalId: string | null = null;
  /** Moves a panel by its header. */
  private readonly panelDrag: PanelDrag;
  /** What the resize bars read from, and where they save. */
  private readonly handleHost: LayoutHandleHost;

  constructor(
    doc: Document,
    private readonly stores: CockpitStoreBundle,
    header: HTMLElement,
    private readonly terminals: SessionTerminalServices | null = null,
    private readonly agents: AgentPanelServices | null = null,
    private readonly settings?: {
      select(): void;
      selectAgents?(): void;
      close(): void;
      selectWorkspace(): void;
    },
    registry?: AgentRegistryHost,
    /** Opens the project picker; the empty state offers it when no project is open. */
    private readonly openProject?: () => void,
    private readonly nativeChat?: NativeChatHost,
  ) {
    this.sessionPanels = new SessionPanels(
      doc,
      stores,
      terminals,
      agents,
      nativeChat,
      settings,
      (chatId) => this.transcripts.get(chatId)?.scroll.startTurn(),
    );
    this.newPanelMenu = new NewPanelMenu(doc, registry);
    this.stopOpenRequests = registry?.onOpenRequested?.((agent) => this.openAgent(agent));
    const onPanelShortcut = (event: KeyboardEvent) => this.runPanelShortcut(event);
    doc.addEventListener("keydown", onPanelShortcut);
    this.stopPanelShortcuts = () => doc.removeEventListener("keydown", onPanelShortcut);
    this.element = doc.createElement("main");
    this.element.className =
      "hilo-zone-3-multichat bg-main border-t border-b border-l border-divider flex flex-col h-full";
    this.element.setAttribute("aria-label", UI_STRINGS.shell.chatGrid);
    this.element.style.minWidth = "0";
    this.element.style.overflow = "hidden";

    this.grid = doc.createElement("section");
    this.grid.className = "hilo-zone-3-grid flex-1 overflow-hidden";
    this.grid.style.display = "flex";
    this.element.append(this.grid);

    const save = (layout: LayoutNode | null) => {
      if (layout && this.shownGroupId) this.stores.setWorkGroupLayout(this.shownGroupId, layout);
    };
    this.handleHost = {
      grid: this.grid,
      layoutRoot: () => this.layoutRoot,
      shownLayout: () => this.shownLayout,
      save,
    };
    this.panelDrag = new PanelDrag({
      grid: this.grid,
      cell: (chatId) => this.cells.get(chatId)?.el,
      shownLayout: () => this.shownLayout,
      maximized: () => this.maximizedId !== null,
      save,
    });

    this.empty = doc.createElement("div");
    this.empty.className = "hilo-group-empty";
    const emptyText = doc.createElement("p");
    emptyText.textContent = UI_STRINGS.chat.emptyGroup;
    this.emptyText = emptyText;
    this.emptyAdd = this.createAddButton(
      doc,
      "hilo-group-empty-add",
      UI_STRINGS.chat.newSession,
      () => this.stores.createChat(this.terminals ? { kind: "terminal" } : undefined),
    );
    this.emptyOpenProject = this.createAddButton(
      doc,
      "hilo-group-empty-add",
      UI_STRINGS.sidebar.openProject,
      () => this.openProject?.(),
    );
    this.emptyOpenProject.title = UI_STRINGS.sidebar.openProjectHint;
    this.emptyTip = doc.createElement("p");
    this.emptyTip.className = "hilo-group-tip";
    this.empty.append(emptyText, this.emptyAdd, this.emptyOpenProject, this.emptyTip);
    this.updateEmptyState();
    this.stopTips = this.startTips(doc);

    this.addButton = this.createAddButton(doc, "hilo-header-tab-add", "", () =>
      this.newPanelMenu.toggle(this.addButton, {
        ...(this.terminals
          ? {
              openTerminal: () => this.stores.createChat({ kind: "terminal", nextToActive: true }),
            }
          : {}),
        ...(this.nativeChat
          ? {
              openLocalChat: () =>
                this.stores.createChat({
                  kind: "agent",
                  native: true,
                  title: UI_STRINGS.chat.localChat,
                  modelName: UI_STRINGS.chat.localChat,
                  nextToActive: true,
                }),
            }
          : {}),
        openAgentInterface: (agent) => this.openAgent(agent),
        installAgents: () => this.settings?.select(),
      }),
    );
    this.addButton.setAttribute("aria-label", UI_STRINGS.chat.newMenu);
    this.addButton.setAttribute("aria-haspopup", "menu");
    this.addButton.setAttribute("aria-expanded", "false");
    this.addButton.innerHTML = PLUS_ICON;
    this.tabs = new HeaderTabs(doc, header, {
      ariaLabel: UI_STRINGS.shell.openSessions,
      dataKey: "chatId",
      closeLabel: (label) =>
        label === "Settings" ? UI_STRINGS.settings.close : UI_STRINGS.chat.closePanel,
      unsavedLabel: UI_STRINGS.editor.unsaved,
      onSelect: (chatId) => {
        if (chatId === "hilo:settings") this.settings?.select();
        else {
          this.settings?.selectWorkspace();
          this.stores.selectChat(chatId);
        }
      },
      onClose: (chatId) => {
        if (chatId === "hilo:settings") this.settings?.close();
        else this.closePanel(chatId);
      },
      trailing: [this.addButton],
    });

    // The panel area drives how many panels fit; it is unknown (no limit) without layout.
    this.resizeObserver =
      typeof ResizeObserver === "undefined"
        ? null
        : new ResizeObserver(() => {
            this.reportArea();
            this.updateActions();
          });
    this.resizeObserver?.observe(this.grid);
  }

  private createAddButton(
    doc: Document,
    className: string,
    label: string,
    onClick: () => void,
  ): HTMLButtonElement {
    const btn = doc.createElement("button");
    btn.type = "button";
    btn.className = className;
    if (label) btn.textContent = label;
    btn.addEventListener("click", () => {
      if (btn.disabled) return;
      onClick();
    });
    return btn;
  }

  /** Rotates the tip; also follows the Tips switch, which another window may change. */
  private startTips(doc: Document): (() => void) | undefined {
    const view = doc.defaultView;
    const show = () => {
      this.emptyTip.hidden = !readStartupPreferences(doc).tips;
      this.emptyTip.textContent =
        UI_STRINGS.chat.tips[this.tipIndex % UI_STRINGS.chat.tips.length] ?? "";
    };
    show();
    if (!view) return undefined;
    const timer = view.setInterval(() => {
      this.tipIndex++;
      show();
    }, TIP_INTERVAL_MS);
    view.addEventListener("storage", show);
    return () => {
      view.clearInterval(timer);
      view.removeEventListener("storage", show);
    };
  }

  /** With no project open, sessions cannot start: the empty group offers to open one instead. */
  private updateEmptyState(): void {
    // Only a host that can open a project offers it (otherwise sessions work without one).
    const noProject =
      this.openProject !== undefined && this.stores.navigation.getState().projectPath === "";
    this.emptyAdd.hidden = noProject;
    this.emptyOpenProject.hidden = !noProject;
    this.emptyText.textContent = noProject ? UI_STRINGS.chat.noProject : UI_STRINGS.chat.emptyGroup;
  }

  private reportArea(): void {
    this.stores.setPanelArea({ widthPx: this.grid.clientWidth, heightPx: this.grid.clientHeight });
  }

  /** Enables the buttons that create or close panels depending on room and running agents. */
  private updateActions(force = false): void {
    const sessionsState = this.stores.sessionsStore.getState();
    const { navigation } = this.stores;
    const nav = navigation.getState();
    const area = this.stores.getPanelArea();
    const key = `${nav.activeGroupId}|${this.layoutShape}|${sessionsState.chats.length}|${area?.widthPx}x${area?.heightPx}|${sessionsState.activeRunningAgentChatId}|${sessionsState.sequentialAgentQueue.join(",")}|${this.maximizedId}`;
    if (!force && key === this.actionsKey) return;
    this.actionsKey = key;
    const noRoom = UI_STRINGS.chat.noRoom;
    const panelCount = panelIds(this.shownLayout).length;
    const canAny = this.stores.canCreateChat();
    for (const btn of [this.addButton, this.emptyAdd]) {
      btn.disabled = !canAny;
      btn.title = canAny ? UI_STRINGS.chat.newSession : noRoom;
    }
    for (const [chatId, cell] of this.cells) {
      const right = this.stores.canCreateChat({ from: chatId, direction: "row" });
      const down = this.stores.canCreateChat({ from: chatId, direction: "column" });
      cell.splitRight.disabled = !right;
      cell.splitRight.title = right ? UI_STRINGS.chat.splitRight : noRoom;
      cell.splitDown.disabled = !down;
      cell.splitDown.title = down ? UI_STRINGS.chat.splitDown : noRoom;
      // Showing one panel alone only makes sense when there are others.
      const alone = this.maximizedId === chatId;
      cell.maximize.hidden = panelCount <= 1;
      cell.maximize.innerHTML = MAXIMIZE_ICON;
      const label = alone ? UI_STRINGS.chat.restorePanels : UI_STRINGS.chat.maximizePanel;
      cell.maximize.setAttribute("aria-label", label);
      cell.maximize.title = label;
      cell.maximize.setAttribute("aria-pressed", String(alone));
    }
  }

  setSettingsTab(open: boolean, active: boolean): void {
    this.settingsOpen = open;
    this.settingsActive = active;
    this.updateTabs();
  }

  update(): void {
    this.updateTabs();
    this.updateGrid();
    this.updateActions();
  }

  async flushTranscripts(): Promise<void> {
    await Promise.all(
      Array.from(this.sessionPanels.agentsById.values(), (pane) => pane.flushTranscript()),
    );
  }

  refreshReviewActions(): void {
    for (const pane of this.sessionPanels.agentsById.values()) pane.refreshReviewActions();
  }

  /** Attaches a note to the next message of the specified chat, or the active chat if omitted. */
  attachToAgent(
    note: ChatNote,
    chatId = this.stores.sessionsStore.getState().activeChatId,
  ): (() => void) | null {
    return this.sessionPanels.agentsById.get(chatId)?.attachNote(note) ?? null;
  }

  destroy(): void {
    this.stopTips?.();
    this.panelDrag.cancel();
    this.resizeObserver?.disconnect();
    this.newPanelMenu.destroy();
    this.stopOpenRequests?.();
    this.stopPanelShortcuts();
    this.sessionPanels.destroy();
    for (const { scroll } of this.transcripts.values()) scroll.destroy();
    this.transcripts.clear();
    this.tabs.destroy();
  }

  /** One header tab per session of the active group; selecting one focuses its panel. */
  private updateTabs(): void {
    const sessionsState = this.stores.sessionsStore.getState();
    const navigation = this.stores.navigation.getState();
    const activeGroup = navigation.groups.find((group) => group.id === navigation.activeGroupId);
    const chatsById = new Map(sessionsState.chats.map((chat) => [chat.chatId, chat]));
    this.sessionPanels.reconcile(sessionsState.chats);
    for (const [id, { scroll }] of this.transcripts) {
      if (!chatsById.has(id)) {
        scroll.destroy();
        this.transcripts.delete(id);
      }
    }
    const chats = (activeGroup?.chatIds ?? [])
      .flatMap((id) => chatsById.get(id) ?? [])
      .filter((chat) => chat.kind === "terminal" || !chat.panelHidden);
    const specs = chats.map((chat): HeaderTabSpec => {
      const token = HILO_DESIGN_TOKENS[chat.validationState];
      const title = sessionTitle(chat);
      return {
        key: chat.chatId,
        label: sessionDisplayTitle(title),
        title: chat.kind === "terminal" ? title : `${title} · ${chat.modelName}`,
        icon: tabIcon(chat, token.icon),
        statusDot: sessionStatusDot(chat),
        selected: !this.settingsActive && chat.chatId === sessionsState.activeChatId,
        closable: this.canCloseSession(chat.chatId),
        data: { validationState: chat.validationState },
      };
    });
    if (this.settingsOpen)
      specs.push({
        key: "hilo:settings",
        label: "Settings",
        icon: { svg: SETTINGS_ICON },
        selected: this.settingsActive,
        data: { view: "settings" },
      });
    this.tabs.update(specs);
  }

  /**
   * The entries of a panel's menu. An agent panel can be reloaded and signed out (or in again);
   * every panel can open Settings and be closed, except the last one or one whose agent runs.
   */
  private panelActions(chatId: string): PanelMenuAction[] {
    const text = UI_STRINGS.chat;
    const doc = this.element.ownerDocument;
    const keyed = (id: PanelShortcutAction, entry: SidebarMenuAction): PanelMenuAction => {
      const hint = shortcutLabel(doc, id);
      return { ...entry, id, ...(hint ? { hint } : {}) };
    };
    const actions: PanelMenuAction[] = [];
    const pane = this.sessionPanels.agentsById.get(chatId);
    if (pane) {
      actions.push(keyed("reload", { label: text.reloadAgent, run: () => pane.reload() }));
      if (pane.canSignOut())
        actions.push(
          keyed("reauthenticate", { label: text.reauthenticate, run: () => pane.reauthenticate() }),
          keyed("logOut", { label: text.logOut, run: () => pane.logOut() }),
        );
    }
    if (this.settings) {
      const settings = this.settings;
      actions.push({
        label: UI_STRINGS.settings.title,
        run: () => settings.select(),
        hint: settingsShortcutLabel(doc),
        separatorBefore: actions.length > 0,
      });
    }
    const closable = this.canCloseSession(chatId);
    actions.push(
      keyed("close", {
        label: text.closePanel,
        run: () => this.closePanel(chatId),
        disabled: !closable,
        ...(closable ? {} : { reason: text.cannotClose }),
        separatorBefore: actions.length > 0,
      }),
    );
    return actions;
  }

  /** A panel shortcut acts on the active panel, as its menu entry would. */
  private runPanelShortcut(event: KeyboardEvent): void {
    const id = panelShortcutAction(this.element.ownerDocument, event);
    const chatId = this.stores.sessionsStore.getState().activeChatId;
    if (!id || !chatId) return;
    const entry = this.panelActions(chatId).find((action) => action.id === id);
    if (!entry || entry.disabled) return;
    event.preventDefault();
    entry.run();
  }

  private closePanel(chatId: string): void {
    const chat = this.stores.sessionsStore.getState().chats.find((item) => item.chatId === chatId);
    if (chat?.kind === "agent" && chat.agentId) this.stores.hideChatPanel(chatId);
    else this.stores.closeChat(chatId);
  }

  /** A session with a running or queued agent cannot be closed. */
  private canCloseSession(chatId: string): boolean {
    const sessionsState = this.stores.sessionsStore.getState();
    return !(
      sessionsState.activeRunningAgentChatId === chatId ||
      sessionsState.sequentialAgentQueue.includes(chatId)
    );
  }

  private updateGrid(): void {
    const sessionsState = this.stores.sessionsStore.getState();
    const navigation = this.stores.navigation.getState();
    const activeGroup = navigation.groups.find((group) => group.id === navigation.activeGroupId);
    const chatsById = new Map(
      sessionsState.chats
        .filter((chat) => chat.kind === "terminal" || !chat.panelHidden)
        .map((chat) => [chat.chatId, chat]),
    );
    let layout = activeGroup ? resolveGroupLayout(activeGroup) : null;
    // A group can still list a chat that no longer exists.
    if (layout && panelIds(layout).some((id) => !chatsById.has(id))) {
      layout = reconcileLayout(
        layout,
        panelIds(layout).filter((id) => chatsById.has(id)),
      );
    }

    this.shownLayout = layout;
    this.shownGroupId = activeGroup?.id ?? null;
    const maximized = activeGroup ? resolveGroupMaximized(activeGroup) : null;
    this.maximizedId = maximized && chatsById.has(maximized) ? maximized : null;
    const shownIds = new Set(panelIds(layout));
    for (const id of this.cells.keys()) if (!shownIds.has(id)) this.cells.delete(id);
    if (!layout) {
      this.layoutRoot = null;
      this.layoutShape = "";
      this.updateEmptyState();
      reconcile(this.grid, [this.empty]);
      return;
    }
    for (const id of shownIds) {
      const chat = chatsById.get(id);
      if (chat) this.updateCell(chat, sessionsState.activeChatId === id);
    }

    // A session shown alone is the whole layout; the other panels stay out of the page (their
    // cells are kept, so they come back as they were) and need no separators.
    const displayed = this.maximizedId ? panel(this.maximizedId) : layout;
    const shape = layoutShape(displayed);
    if (this.layoutRoot?.isConnected && shape === this.layoutShape) {
      applySizes(displayed, this.layoutRoot, true);
      this.startVisibleTerminals(sessionsState.activeChatId);
      return;
    }
    this.layoutRoot = this.buildLayout(displayed, true, []);
    this.layoutShape = shape;
    reconcile(this.grid, [this.layoutRoot]);
    for (const id of panelIds(displayed)) {
      this.sessionPanels.agentsById.get(id)?.restoreScroll();
      this.transcripts.get(id)?.scroll.restore();
    }
    this.startVisibleTerminals(sessionsState.activeChatId);
  }

  /** Starts the shells that are on screen and gives the keyboard to a newly selected one. */
  private startVisibleTerminals(activeChatId: string): void {
    for (const [id, pane] of this.sessionPanels.terminalsById) {
      if (!pane.element.isConnected) continue;
      void pane.ensureStarted().then(() => {
        // Starting is asynchronous: the user may have hidden/closed the panel meanwhile.
        if (
          pane.element.isConnected &&
          this.stores.sessionsStore.getState().activeChatId === id &&
          this.focusedTerminalId !== id
        ) {
          this.focusedTerminalId = id;
          pane.focus();
        }
      });
    }
    if (!this.sessionPanels.terminalsById.has(activeChatId)) this.focusedTerminalId = null;
  }

  /** `path` is the child indices from the root to `node`; separators remember it. */
  private buildLayout(node: LayoutNode, isRoot: boolean, path: readonly number[]): HTMLElement {
    let el: HTMLElement;
    if (node.kind === "panel") {
      el = (this.cells.get(node.id) as ChatCellNodes).el;
    } else {
      el = this.grid.ownerDocument.createElement("div");
      el.className = "hilo-layout-split";
      el.dataset.direction = node.direction;
      el.append(
        ...node.children.map((child, index) => this.buildLayout(child, false, [...path, index])),
      );
      // After the children, so `children[i]` stays the i-th child; they are positioned by sizes.
      for (let boundary = 0; boundary < node.children.length - 1; boundary += 1) {
        el.append(createSeparator(this.handleHost, node.direction, path, boundary));
      }
    }
    el.classList.toggle("hilo-layout-root", isRoot);
    applySizes(node, el, isRoot);
    return el;
  }

  private updateCell(chat: CockpitChatTab, active: boolean): HTMLElement {
    const sessionsState = this.stores.sessionsStore.getState();
    let cell = this.cells.get(chat.chatId);
    if (!cell) {
      cell = this.createCell(chat.chatId, chat.kind === "terminal" ? "terminal" : "agent");
      this.cells.set(chat.chatId, cell);
    }
    const title = sessionTitle(chat);
    const mark = chat.kind === "terminal" && !chat.detectedAgentId ? "" : (sessionIcon(chat) ?? "");
    if (cell.titleIcon.innerHTML !== mark) cell.titleIcon.innerHTML = mark;
    cell.titleIcon.hidden = mark === "";
    const statusDot = mark || chat.kind === "agent" ? sessionStatusDot(chat) : null;
    cell.titleStatusDot.hidden = !statusDot;
    if (statusDot) {
      cell.titleStatusDot.dataset.status = statusDot;
      cell.titleStatusDot.innerHTML = statusDot === "running" ? SPINNER_ICON : "";
    } else {
      delete cell.titleStatusDot.dataset.status;
      cell.titleStatusDot.innerHTML = "";
    }
    if (chat.kind === "terminal") {
      const pane = this.sessionPanels.ensureTerminal(chat);
      if (pane && pane.element.parentElement !== cell.el) cell.el.append(pane.element);
      cell.el.dataset.kind = "terminal";
      cell.el.dataset.active = String(active);
      cell.el.setAttribute("aria-label", title);
      if (cell.titleText.textContent !== title) cell.titleText.textContent = title;
      cell.titleText.title = title;
      return cell.el;
    }
    const token = HILO_DESIGN_TOKENS[chat.validationState];
    if (this.agents && chat.agentId) {
      const pane = this.sessionPanels.ensureAgent(chat);
      if (pane.element.parentElement !== cell.el) cell.el.append(pane.element);
      cell.logs.hidden = true;
    }
    cell.el.dataset.validationState = chat.validationState;
    cell.el.dataset.active = String(active);
    cell.el.setAttribute("aria-label", uiText.chatCell(chat.title, token.labelEn));
    // Exact 2px Hilo state border from DESIGN_SYSTEM.md §2
    const isLight = cell.el.ownerDocument.documentElement.dataset.theme === "light";
    cell.el.style.border = `2px solid ${isLight ? token.lightBorder : token.darkBorder}`;
    cell.el.style.backgroundColor = isLight ? token.lightBg : token.darkBg;
    cell.el.style.color = isLight ? token.lightText : token.darkText;
    const headerText = uiText.chatCellHeader(token.icon, chat.title, chat.modelName, token.labelEn);
    // The title is just the session's name ("New session #8"); the model and the validation
    // state stay available as its tooltip.
    const plainTitle = sessionDisplayTitle(chat.title);
    if (cell.titleText.textContent !== plainTitle) cell.titleText.textContent = plainTitle;
    cell.titleText.title = headerText;
    if (!chat.agentId || !this.agents) {
      const transcript = this.transcript(chat.chatId);
      const thread = transcript.scroll.element;
      if (!chat.agentId && this.nativeChat) {
        const pane = this.sessionPanels.ensureNative(chat.chatId);
        if (pane.wrapper.parentElement !== cell.el) cell.el.append(pane.wrapper);
        if (thread.parentElement !== pane.wrapper) pane.wrapper.prepend(thread);
        pane.update();
      } else if (thread.parentElement !== cell.el) {
        cell.el.insertBefore(thread, cell.logs);
      }
      this.renderTranscript(transcript, sessionsState.messagesByChatId[chat.chatId] ?? []);
    }
    const logs = sessionsState.terminalLogsByChatId[chat.chatId] ?? [];
    cell.logs.dataset.logCount = String(logs.length);
    cell.logs.textContent = logs.slice(-5).join("\n");
    return cell.el;
  }

  private transcript(chatId: string): Transcript {
    const existing = this.transcripts.get(chatId);
    if (existing) return existing;
    const scroll = new ChatScroll(this.grid.ownerDocument);
    scroll.viewport.classList.add("hilo-chat-cell-messages");
    scroll.content.setAttribute("role", "log");
    scroll.content.setAttribute("aria-live", "polite");
    const transcript: Transcript = { scroll, rows: new Map() };
    this.transcripts.set(chatId, transcript);
    return transcript;
  }

  private renderTranscript(transcript: Transcript, messages: readonly CockpitChatMessage[]): void {
    if (transcript.messages === messages) return;
    transcript.messages = messages;
    const rows = new Map<string, { message: CockpitChatMessage; element: HTMLElement }>();
    let prompt: HTMLElement | undefined;
    for (const message of messages) {
      const previous = transcript.rows.get(message.messageId);
      const element = previous?.element ?? this.grid.ownerDocument.createElement("article");
      if (message !== previous?.message)
        renderChatMessage(element, message.role, message.content, message.renderedHtmlBlocks);
      rows.set(message.messageId, { message, element });
      if (message.role === "user") prompt = element;
    }
    transcript.rows = rows;
    reconcile(
      transcript.scroll.content,
      Array.from(rows.values(), ({ element }) => element),
    );
    transcript.scroll.rendered(prompt);
  }

  private openAgent(agent: InstalledAgent): void {
    this.settings?.selectWorkspace();
    this.stores.createChat({
      kind: "agent",
      agentId: agent.agentId,
      agentName: agent.name,
      title: agent.name,
      modelName: agent.name,
      nextToActive: true,
    });
  }

  private createCell(chatId: string, kind: "agent" | "terminal"): ChatCellNodes {
    const doc = this.grid.ownerDocument;
    const el = doc.createElement("section");
    el.className = "hilo-chat-cell";
    el.dataset.chatId = chatId;
    // Working inside a panel (clicking its body, or focusing its terminal) selects it, so the
    // header tab and the active panel follow where the user is.
    const selectFromInside = () => {
      if (this.stores.sessionsStore.getState().activeChatId !== chatId)
        this.stores.selectChat(chatId);
    };
    el.addEventListener("pointerdown", selectFromInside);
    el.addEventListener("focusin", selectFromInside);
    const header = doc.createElement("div");
    header.className = "hilo-chat-cell-header";
    header.title = UI_STRINGS.chat.movePanel;
    header.addEventListener("click", () => this.stores.selectChat(chatId));
    header.addEventListener("pointerdown", (event) => this.panelDrag.begin(chatId, header, event));
    header.addEventListener("pointermove", (event) => this.panelDrag.move(event));
    header.addEventListener("pointerup", (event) => this.panelDrag.end(event));
    header.addEventListener("pointercancel", () => this.panelDrag.cancel());
    const title = doc.createElement("span");
    title.className = "hilo-chat-cell-title";
    const titleIconWrap = doc.createElement("span");
    titleIconWrap.className = "hilo-chat-cell-title-icon-wrap";
    const titleIcon = doc.createElement("span");
    titleIcon.className = "hilo-chat-cell-title-icon";
    titleIcon.setAttribute("aria-hidden", "true");
    titleIcon.hidden = true;
    const titleStatusDot = doc.createElement("span");
    titleStatusDot.className = "hilo-chat-cell-status-dot";
    titleStatusDot.setAttribute("aria-hidden", "true");
    titleStatusDot.hidden = true;
    titleIconWrap.append(titleIcon, titleStatusDot);
    const titleText = doc.createElement("span");
    const titleViewport = doc.createElement("span");
    attachMarquee(titleViewport, titleText);
    title.append(titleIconWrap, titleViewport);
    const actions = doc.createElement("div");
    actions.className = "hilo-chat-cell-actions";
    const action = (className: string, icon: string, label: string, run: () => void) => {
      const btn = doc.createElement("button");
      btn.type = "button";
      btn.className = `hilo-chat-cell-action ${className}`;
      btn.innerHTML = icon;
      btn.setAttribute("aria-label", label);
      btn.title = label;
      // The header selects the chat on click: acting on a panel must not also do that.
      btn.addEventListener("click", (event) => {
        event.stopPropagation();
        if (!btn.disabled) run();
      });
      return btn;
    };
    const splitRight = action(
      "hilo-split-right",
      SPLIT_RIGHT_ICON,
      UI_STRINGS.chat.splitRight,
      () =>
        this.stores.createChat({
          from: chatId,
          direction: "row",
          ...(kind === "terminal" ? { kind } : {}),
        }),
    );
    const splitDown = action("hilo-split-down", SPLIT_DOWN_ICON, UI_STRINGS.chat.splitDown, () =>
      this.stores.createChat({
        from: chatId,
        direction: "column",
        ...(kind === "terminal" ? { kind } : {}),
      }),
    );
    const maximize = action(
      "hilo-maximize-panel",
      MAXIMIZE_ICON,
      UI_STRINGS.chat.maximizePanel,
      () => this.stores.toggleMaximizeChat(chatId),
    );
    // Double click on the title shows the panel alone, like the maximize button.
    header.addEventListener("dblclick", (event) => {
      if ((event.target as HTMLElement).closest("button")) return;
      this.stores.toggleMaximizeChat(chatId);
    });
    // The panel's menu: closing it, and for an agent reloading and signing in again.
    const menu = new SidebarMenu(el);
    const more = action("hilo-panel-menu", MORE_ICON, UI_STRINGS.chat.panelMenu, () =>
      menu.open(more, this.panelActions(chatId)),
    );
    more.setAttribute("aria-haspopup", "menu");
    more.setAttribute("aria-expanded", "false");
    actions.append(splitRight, splitDown, maximize, more);
    header.append(title, actions);
    const logs = doc.createElement("div");
    logs.className = "hilo-chat-cell-logs";
    if (kind === "terminal") logs.hidden = true;
    el.append(header, logs);
    return {
      el,
      header,
      title,
      titleIcon,
      titleStatusDot,
      titleText,
      splitRight,
      splitDown,
      maximize,
      more,
      logs,
      kind,
    };
  }
}
